//! A [`Write`] wrapper that prefixes each line with a label (e.g., `[pkg#task] `).

use std::io::{self, Write};

/// Writer that prefixes each complete line with a label.
///
/// Data is buffered internally. On [`flush`](Write::flush), complete lines
/// (terminated by `\n`) are written to the inner writer with the prefix
/// prepended. Any trailing partial line is kept in the buffer until the
/// next flush.
pub struct LabeledWriter {
    inner: Box<dyn Write>,
    prefix: Vec<u8>,
    buffer: Vec<u8>,
    /// Length of the complete lines at the start of `buffer`. Kept up to date
    /// by `write`, so that a long partial line isn't searched for a newline
    /// again on each flush.
    complete_len: usize,
}

impl LabeledWriter {
    pub fn new(inner: Box<dyn Write>, prefix: Vec<u8>) -> Self {
        Self { inner, prefix, buffer: Vec::new(), complete_len: 0 }
    }
}

impl Write for LabeledWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if let Some(last_nl) = buf.iter().rposition(|&b| b == b'\n') {
            self.complete_len = self.buffer.len() + last_nl + 1;
        }
        self.buffer.extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        if self.complete_len == 0 {
            // No complete lines yet — keep buffering.
            return Ok(());
        }

        // Split off the complete lines from any trailing partial line.
        let remaining = self.buffer.split_off(std::mem::take(&mut self.complete_len));
        let complete = std::mem::replace(&mut self.buffer, remaining);

        // Batch prefix + line into a single write to reduce syscall overhead.
        let mut prefixed = Vec::new();
        for line in complete.split_inclusive(|&b| b == b'\n') {
            prefixed.extend_from_slice(&self.prefix);
            prefixed.extend_from_slice(line);
        }
        self.inner.write_all(&prefixed)?;

        self.inner.flush()
    }
}

impl Drop for LabeledWriter {
    fn drop(&mut self) {
        // Flush any remaining partial line on drop.
        if !self.buffer.is_empty() {
            let buf = std::mem::take(&mut self.buffer);
            let _ = self.inner.write_all(&self.prefix);
            let _ = self.inner.write_all(&buf);
            let _ = self.inner.flush();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn labeled_output(prefix: &str, chunks: &[&[u8]]) -> Vec<u8> {
        let output = Vec::new();
        let mut writer = LabeledWriter::new(Box::new(output), prefix.as_bytes().to_vec());
        for chunk in chunks {
            writer.write_all(chunk).unwrap();
            writer.flush().unwrap();
        }
        drop(writer);
        // We need to get the inner writer back — reconstruct by running again
        // and capturing output via a shared buffer.
        let output = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        let output_clone = std::rc::Rc::clone(&output);
        {
            let mut writer =
                LabeledWriter::new(Box::new(RcWriter(output_clone)), prefix.as_bytes().to_vec());
            for chunk in chunks {
                writer.write_all(chunk).unwrap();
                writer.flush().unwrap();
            }
        }
        std::rc::Rc::try_unwrap(output).unwrap().into_inner()
    }

    struct RcWriter(std::rc::Rc<std::cell::RefCell<Vec<u8>>>);

    impl Write for RcWriter {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            self.0.borrow_mut().extend_from_slice(buf);
            Ok(buf.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    /// (case, prefix, chunks written and flushed in order, expected output)
    type LabeledCase<'a> = (&'a str, &'a str, &'a [&'a [u8]], &'a [u8]);

    #[test]
    fn prefixes_each_line() {
        let cases: &[LabeledCase<'_>] = &[
            ("single complete line", "[app] ", &[b"hello\n"], b"[app] hello\n"),
            (
                "multiple lines in one chunk",
                "[a] ",
                &[b"line1\nline2\n"],
                b"[a] line1\n[a] line2\n",
            ),
            ("partial line flushed on drop", "[x] ", &[b"no newline"], b"[x] no newline"),
            ("split across chunks", "[p] ", &[b"split ", b"line\n"], b"[p] split line\n"),
            ("empty line", "[e] ", &[b"\n"], b"[e] \n"),
            ("multiple flushes with partial", "[m] ", &[b"a\nb", b"c\n"], b"[m] a\n[m] bc\n"),
        ];
        for &(case, prefix, chunks, expected) in cases {
            assert_eq!(labeled_output(prefix, chunks), expected, "{case}");
        }
    }

    /// Checks what has reached the inner writer after each flush, not only at
    /// the end, so a line that is held back or sent early is noticed.
    #[test]
    fn flush_writes_only_complete_lines() {
        /// (chunks written before one flush, total output after it)
        type Step<'a> = (&'a [&'a [u8]], &'a [u8]);

        let steps: &[Step<'_>] = &[
            (&[], b""),
            (&[b"a"], b""),
            (&[], b""),
            (&[b"b", b"c"], b""),
            // The newline comes first in its chunk, after flushes without one.
            (&[b"\nd"], b"> abc\n"),
            (&[], b"> abc\n"),
            // Several writes before a flush, with the last newline not in the last write.
            (&[b"e\n", b"f\ng", b"h", b""], b"> abc\n> de\n> f\n"),
            // The new partial line is longer than the lines before it.
            (&[b"ijklmnopqrstuvwxyz"], b"> abc\n> de\n> f\n"),
            (&[b"\n"], b"> abc\n> de\n> f\n> ghijklmnopqrstuvwxyz\n"),
            (&[b"\n\n"], b"> abc\n> de\n> f\n> ghijklmnopqrstuvwxyz\n> \n> \n"),
        ];

        let output = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        let mut writer =
            LabeledWriter::new(Box::new(RcWriter(std::rc::Rc::clone(&output))), b"> ".to_vec());
        for (index, &(chunks, expected)) in steps.iter().enumerate() {
            for chunk in chunks {
                writer.write_all(chunk).unwrap();
            }
            writer.flush().unwrap();
            assert_eq!(output.borrow().as_slice(), expected, "step {index}");
        }
    }

    /// A failed flush drops the lines it tried to write, and the partial line
    /// after them is still completed by later writes.
    #[test]
    fn continues_after_write_error() {
        /// Accepts `accept` bytes, then fails once, then works again.
        struct FailOnce {
            inner: RcWriter,
            accept: usize,
            failed: bool,
        }

        impl Write for FailOnce {
            fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
                if self.failed {
                    return self.inner.write(buf);
                }
                if self.accept == 0 {
                    self.failed = true;
                    return Err(io::ErrorKind::BrokenPipe.into());
                }
                let len = buf.len().min(self.accept);
                self.accept -= len;
                self.inner.write(&buf[..len])
            }

            fn flush(&mut self) -> io::Result<()> {
                self.inner.flush()
            }
        }

        let output = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        let inner =
            FailOnce { inner: RcWriter(std::rc::Rc::clone(&output)), accept: 5, failed: false };
        let mut writer = LabeledWriter::new(Box::new(inner), b"> ".to_vec());

        writer.write_all(b"one\ntwo\nth").unwrap();
        assert_eq!(writer.flush().unwrap_err().kind(), io::ErrorKind::BrokenPipe);
        assert_eq!(output.borrow().as_slice(), b"> one");

        writer.flush().unwrap();
        assert_eq!(output.borrow().as_slice(), b"> one");

        writer.write_all(b"ree\nend").unwrap();
        writer.flush().unwrap();
        assert_eq!(output.borrow().as_slice(), b"> one> three\n");

        drop(writer);
        assert_eq!(output.borrow().as_slice(), b"> one> three\n> end");
    }
}
