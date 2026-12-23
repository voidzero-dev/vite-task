use core::alloc::Allocator;

use bstr::BStr;
use fspy_shared::ipc::{AccessChannelConf, IpcStr};
use wincode::{SchemaRead, SchemaWrite};

/// The payload as it travels between processes.
///
/// A payload is a view: every path in it borrows from storage its producer
/// owns — the supervisor's session state, or the storage a
/// [`decode_payload_from_env`] caller supplies — so serializing one, and
/// deserializing one in the preload, allocates nothing for the borrowed
/// fields.
#[derive(Debug, SchemaWrite, SchemaRead)]
pub struct Payload<'a> {
    pub ipc_channel_conf: AccessChannelConf<'a>,
    pub preload_path: &'a IpcStr,
    pub artifacts: Artifacts<'a>,
    /// Whether this macOS version's `posix_spawn_file_actions_t` matches the
    /// XNU `struct _posix_spawn_file_actions` layout verified once in the
    /// supervisor.
    pub spawn_file_actions_layout_verified: bool,
}

#[derive(Debug, SchemaWrite, SchemaRead, Clone, Copy)]
pub struct Artifacts<'a> {
    pub bash_path: &'a IpcStr,
    pub coreutils_path: &'a IpcStr,
}

pub(crate) const PAYLOAD_ENV_NAME: &str = "FSPY_PAYLOAD";

/// A payload together with its encoded form, for handing to child processes.
///
/// Like [`Payload`], this is strictly a view: it lives as long as the
/// storage [`decode_payload_from_env`] allocated into.
pub struct EncodedPayload<'a> {
    pub payload: Payload<'a>,
    pub encoded_string: &'a BStr,
}

// Seals the view-only design: every field is an inert borrow of leaked
// bytes. A retained allocator handle is interior-mutable and would fail
// this assertion.
const _: () = {
    const fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<EncodedPayload<'static>>();
};

/// Encodes the payload into its base64 environment form and assembles the
/// [`EncodedPayload`] that travels to child processes.
///
/// The serialization buffer is transient; the encoded string is leaked
/// into `allocator`, and `A: 'a` bounds the result's lifetime just as in
/// [`decode_payload_from_env`].
///
/// # Panics
///
/// Panics if serialization fails, which should never happen for valid
/// [`Payload`] structs.
#[must_use]
pub fn encode_payload<'a, A: Allocator + Clone + 'a>(
    payload: Payload<'a>,
    allocator: A,
) -> EncodedPayload<'a> {
    let encoded_string = BStr::new(crate::codec::encode(&payload, allocator));
    EncodedPayload { payload, encoded_string }
}

/// Decodes the fspy payload from an iterator over environment entries.
///
/// The returned payload borrows allocations that are leaked into
/// `allocator` and never individually freed. `A: 'a` bounds the payload's
/// lifetime: a borrowed bump yields a payload that dies with the borrow,
/// and a `'static` allocator yields a `'static` payload outright.
///
/// The payload never borrows the process environment itself: the
/// environment is not stable storage (any `setenv` may move or rewrite it),
/// so the encoded value is copied out before it is used.
///
/// # Errors
///
/// Returns an error if the payload environment variable is missing, base64
/// decoding fails, or deserialization fails.
pub fn decode_payload_from_env<'a, A: Allocator + Clone + 'a>(
    mut envs: impl Iterator<Item = fspy_nostd::env::Entry>,
    allocator: A,
) -> anyhow::Result<EncodedPayload<'a>> {
    let Some(encoded_string) = envs.find_map(|(name, value)| {
        if AsRef::<[u8]>::as_ref(name) == PAYLOAD_ENV_NAME.as_bytes() {
            value.map(|value| {
                let mut encoded = Vec::with_capacity_in(value.as_units().len(), allocator.clone());
                encoded.extend_from_slice(value.as_units());
                BStr::new(encoded.leak())
            })
        } else {
            None
        }
    }) else {
        anyhow::bail!("Environment variable '{PAYLOAD_ENV_NAME}' not found");
    };

    let payload: Payload<'a> = crate::codec::decode(encoded_string, allocator)
        .map_err(|_| anyhow::anyhow!("Environment variable '{PAYLOAD_ENV_NAME}' is invalid"))?;
    Ok(EncodedPayload { payload, encoded_string })
}
