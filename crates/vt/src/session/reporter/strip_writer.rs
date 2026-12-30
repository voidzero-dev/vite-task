//! A [`Write`] wrapper that strips ANSI escape sequences.

use std::io::{self, Write};

use anstream::adapter::StripBytes;

/// How many stripped bytes to collect before passing them on, so replaying a
/// large output doesn't hold a second copy of it.
const CAPACITY: usize = 64 * 1024;

/// Writer that strips ANSI escape sequences, like [`anstream::StripStream`],
/// but passes the text between them on together instead of piece by piece.
/// Stdout writes out every line it gets, so with coloured output, each piece
/// would cost a system call.
///
/// Every write passes all of its text on before it returns, so output without
/// a newline isn't held back.
///
/// `inner` has to handle [`io::ErrorKind::WouldBlock`] itself, as
/// `RetryingWriter` does. A failed write can't be repeated: part of its text
/// may be written already.
pub struct StripWriter<W> {
    inner: W,
    state: StripBytes,
    /// Text of the current write that isn't passed on yet.
    text: Vec<u8>,
}

impl<W> StripWriter<W> {
    pub fn new(inner: W) -> Self {
        Self { inner, state: StripBytes::new(), text: Vec::new() }
    }
}

impl<W: Write> Write for StripWriter<W> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        // Drops what a failed write left behind.
        self.text.clear();
        for piece in self.state.strip_next(buf) {
            if self.text.len() + piece.len() > CAPACITY {
                self.inner.write_all(&self.text)?;
                self.text.clear();
            }
            if piece.len() > CAPACITY {
                self.inner.write_all(piece)?;
            } else {
                self.text.extend_from_slice(piece);
            }
        }
        self.inner.write_all(&self.text)?;
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

#[cfg(test)]
mod tests {
    use std::iter;

    use super::{
        super::retrying_writer::{RetryingWriter, WaitWritable},
        *,
    };

    /// Records each write it gets.
    #[derive(Default)]
    struct Writes(Vec<Vec<u8>>);

    impl Write for Writes {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            self.0.push(buf.to_vec());
            Ok(buf.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    /// A sink that keeps failing: it alternates between `WouldBlock`,
    /// `Interrupted` and taking only the first few bytes.
    struct FaultySink<'a> {
        calls: usize,
        written: &'a mut Vec<u8>,
    }

    impl Write for FaultySink<'_> {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            self.calls += 1;
            match self.calls % 3 {
                0 => Err(io::ErrorKind::WouldBlock.into()),
                1 => Err(io::ErrorKind::Interrupted.into()),
                _ => {
                    let n = buf.len().min(1 + self.calls % 7);
                    self.written.extend_from_slice(&buf[..n]);
                    Ok(n)
                }
            }
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    impl WaitWritable for FaultySink<'_> {
        fn wait_writable(&self) -> io::Result<()> {
            Ok(())
        }
    }

    /// What `StripStream` writes for the same writes.
    fn strip_stream_output<'a>(writes: impl IntoIterator<Item = &'a [u8]>) -> Vec<u8> {
        let mut stream = anstream::StripStream::new(Vec::new());
        for write in writes {
            stream.write_all(write).unwrap();
        }
        stream.into_inner()
    }

    /// Text and escape sequences, complete, malformed and cut off, and valid
    /// and invalid UTF-8.
    const FRAGMENTS: &[&[u8]] = &[
        b"text",
        b"\n",
        b"\r\n",
        b"\t",
        b"\x1b[31m",
        b"\x1b[0m",
        b"\x1b[38;2;1;2;3m",
        b"\x1b]8;;https://example.com\x1b\\",
        b"\x1b]0;title\x07",
        b"\x1b[3\n1m",
        b"\x1b[",
        b"\x1b",
        b"\x07",
        b"\x7f",
        "é".as_bytes(),
        "世界".as_bytes(),
        "🚀".as_bytes(),
        b"\xf0\x9f",
        b"\xe4",
        b"\x80",
        b"\x9b",
        b"\xff",
    ];

    /// `len` fragments in an order that `seed` determines.
    fn mixed_input(seed: u32, len: usize) -> Vec<u8> {
        let mut random = seed;
        iter::repeat_with(|| {
            random = random.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            FRAGMENTS[(random >> 16) as usize % FRAGMENTS.len()]
        })
        .take(len)
        .flatten()
        .copied()
        .collect()
    }

    #[test]
    fn passes_the_text_of_a_write_on_in_one_write() {
        let mut writer = StripWriter::new(Writes::default());
        writer.write_all(b"\x1b[31mred\x1b[0m\n\x1b[32mgreen\x1b[0m\n").unwrap();
        // Without a newline or a flush, such as a prompt.
        writer.write_all(b"\x1b[1mContinue?\x1b[0m ").unwrap();

        assert_eq!(writer.inner.0, [&b"red\ngreen\n"[..], b"Continue? "]);
    }

    #[test]
    fn output_is_the_same_as_from_strip_stream() {
        for seed in 0..200 {
            let input = mixed_input(seed, 60);
            for write_len in [1, 2, 3, 7, 64, input.len()] {
                let mut writer = StripWriter::new(Vec::new());
                for write in input.chunks(write_len) {
                    writer.write_all(write).unwrap();
                }
                assert_eq!(
                    writer.inner,
                    strip_stream_output(input.chunks(write_len)),
                    "seed {seed}, {write_len} bytes per write"
                );
            }
        }
    }

    /// Each padding puts something else at the point where the collected text
    /// is passed on.
    #[test]
    fn large_writes_are_passed_on_in_bounded_pieces() {
        let line = "\x1b[31m世\x1b[0m🚀\n";
        for padding in 0..line.len() {
            let mut input = vec![b'.'; padding];
            input.extend_from_slice(&line.as_bytes().repeat(3 * CAPACITY / line.len()));
            input.extend_from_slice(&mixed_input(1, 40_000));

            let mut writer = StripWriter::new(Writes::default());
            writer.write_all(&input).unwrap();

            let passed_on = writer.inner.0;
            assert!(passed_on.iter().all(|text| text.len() <= CAPACITY));
            assert!(passed_on.len() < 10, "{} writes", passed_on.len());
            assert!(
                passed_on.concat() == strip_stream_output([&input[..]]),
                "wrong output with {padding} bytes of padding"
            );
        }
    }

    #[test]
    fn text_larger_than_the_buffer_stays_in_order() {
        let before = vec![b'a'; CAPACITY - 1];
        let large = vec![b'b'; CAPACITY + 1];
        let after = vec![b'c'; CAPACITY];
        let input = [&before, &large, &after].map(Vec::as_slice).join(&b"\x1b[31m"[..]);

        let mut writer = StripWriter::new(Writes::default());
        writer.write_all(&input).unwrap();

        assert!(writer.inner.0.concat() == [before, large, after].concat());
    }

    #[test]
    fn faulty_sink_gets_every_byte_once() {
        for seed in 0..50 {
            let input = mixed_input(seed, 200);
            for write_len in [1, 5, 100, input.len()] {
                let mut written = Vec::new();
                let sink = FaultySink { calls: 0, written: &mut written };
                let mut writer = StripWriter::new(RetryingWriter::new(sink));
                for write in input.chunks(write_len) {
                    writer.write_all(write).unwrap();
                }
                assert_eq!(
                    written,
                    strip_stream_output(input.chunks(write_len)),
                    "seed {seed}, {write_len} bytes per write"
                );
            }
        }
    }

    #[test]
    fn failed_write_is_returned_and_not_repeated() {
        /// Takes two bytes, then fails once, then takes everything.
        #[derive(Default)]
        struct FailsOnce {
            calls: usize,
            written: Vec<u8>,
        }

        impl Write for FailsOnce {
            fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
                self.calls += 1;
                let n = match self.calls {
                    1 => 2,
                    2 => return Err(io::ErrorKind::BrokenPipe.into()),
                    _ => buf.len(),
                };
                self.written.extend_from_slice(&buf[..n]);
                Ok(n)
            }

            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }

        let mut writer = StripWriter::new(FailsOnce::default());
        let error = writer.write_all(b"\x1b[31mlost\x1b[0m").unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::BrokenPipe);
        assert_eq!(writer.inner.calls, 2);

        writer.write_all(b"\x1b[31mnext\x1b[0m").unwrap();
        assert_eq!(writer.inner.written, b"lonext");
    }
}
