// SPDX-License-Identifier: GPL-3.0-only

//! Private D-Bus contract between the system daemon and the session agents.
//!
//! The daemon (root) owns the virtio-serial port and the host session. Each
//! graphical session runs a session agent as its user, which connects to
//! [`SOCKET`]: a peer-to-peer D-Bus connection, the daemon being the server
//! (`EXTERNAL` authentication, so it knows the agent's uid and pid). On it:
//!
//! * the session agent serves [`SESSION_PATH`] (`fr.ameleo.DisplayAgent.Session1`):
//!   what the host asks of the user's desktop (clipboard, files, consent);
//! * the daemon serves [`DAEMON_PATH`] (`fr.ameleo.DisplayAgent.Daemon1`):
//!   what the desktop tells the host (clipboard changes, pastes of host
//!   data, the user's consent answers).
//!
//! Only the agent of the active session of seat0 gets host requests.

use proto::Error;

pub const SOCKET: &str = "/run/ameleo-display-agent/session.sock";

/// [`SOCKET`], or `AMELEO_DISPLAY_AGENT_SOCKET` (tests, development).
pub fn socket() -> std::path::PathBuf {
    std::env::var_os("AMELEO_DISPLAY_AGENT_SOCKET")
        .map(Into::into)
        .unwrap_or_else(|| SOCKET.into())
}

pub const SESSION_PATH: &str = "/fr/ameleo/DisplayAgent/Session";
pub const DAEMON_PATH: &str = "/fr/ameleo/DisplayAgent/Daemon";

#[zbus::proxy(
    interface = "fr.ameleo.DisplayAgent.Session1",
    default_service = "fr.ameleo.DisplayAgent.Session",
    default_path = "/fr/ameleo/DisplayAgent/Session"
)]
pub trait Session {
    /// The host owns the clipboard, with `mimes`.
    fn clipboard_grab(&self, serial: u32, mimes: Vec<String>) -> zbus::Result<()>;
    /// The host gave up its ownership.
    fn clipboard_release(&self) -> zbus::Result<()>;
    /// The guest clipboard in the first of `mimes` it can give.
    fn clipboard_request(&self, mimes: Vec<String>) -> zbus::Result<(String, Vec<u8>)>;
    /// Sends the current guest clipboard again (`ClipboardGrabbed`).
    fn announce(&self) -> zbus::Result<()>;

    /// `FileClipboard1`, for the files copied in the guest.
    fn lock_clip_data(&self, clip_data_id: u32) -> zbus::Result<()>;
    fn unlock_clip_data(&self, clip_data_id: u32) -> zbus::Result<()>;
    #[allow(clippy::too_many_arguments)]
    fn file_contents(
        &self,
        lindex: i32,
        flags: u32,
        position: u64,
        requested: u32,
        clip_data_id: u32,
        has_clip_data_id: bool,
    ) -> zbus::Result<Vec<u8>>;

    /// The host session ended or the client went away: drop the host
    /// clipboard.
    fn reset(&self) -> zbus::Result<()>;
}

#[zbus::proxy(
    interface = "fr.ameleo.DisplayAgent.Daemon1",
    default_service = "fr.ameleo.DisplayAgent.Daemon",
    default_path = "/fr/ameleo/DisplayAgent/Daemon"
)]
pub trait Daemon {
    /// The guest clipboard changed.
    fn clipboard_grabbed(&self, serial: u32, mimes: Vec<String>) -> zbus::Result<()>;
    /// The guest clipboard holds nothing exportable anymore.
    fn clipboard_released(&self) -> zbus::Result<()>;
    /// `Host.FileClipboard1`, for the host files pasted in the guest.
    fn host_lock_clip_data(&self, clip_data_id: u32) -> zbus::Result<()>;
    fn host_unlock_clip_data(&self, clip_data_id: u32) -> zbus::Result<()>;
    #[allow(clippy::too_many_arguments)]
    fn host_file_contents(
        &self,
        lindex: i32,
        flags: u32,
        position: u64,
        requested: u32,
        clip_data_id: u32,
        has_clip_data_id: bool,
    ) -> zbus::Result<Vec<u8>>;
    /// A guest app pastes host data: `Host.Clipboard1.Request`.
    fn host_clipboard_request(
        &self,
        serial: u32,
        mimes: Vec<String>,
    ) -> zbus::Result<(String, Vec<u8>)>;
    /// The user answered consent request `id` ([`SessionConsent`]).
    fn consent_answer(&self, id: u32, granted: bool) -> zbus::Result<()>;
    /// The user stopped every consent granted, or the control ones.
    fn consent_stop(&self, control_only: bool) -> zbus::Result<()>;
}

/// The consent requests and the consents granted, as the session agent
/// shows them, on [`SESSION_PATH`]. The daemon decides (expiry, locks); the
/// agent only shows and tells the user's answers (`Daemon1.ConsentAnswer`,
/// `Daemon1.ConsentStop`). `kind` is a `proto::consent` kind.
#[zbus::proxy(
    interface = "fr.ameleo.DisplayAgent.Consent1",
    default_service = "fr.ameleo.DisplayAgent.Session",
    default_path = "/fr/ameleo/DisplayAgent/Session"
)]
pub trait SessionConsent {
    /// Asks the user whether `who` may do `kind`; the daemon refuses it
    /// after `timeout_secs`.
    fn ask(&self, id: u32, kind: u32, who: &str, timeout_secs: u32) -> zbus::Result<()>;
    /// Request `id` is no longer to be answered.
    fn withdraw(&self, id: u32) -> zbus::Result<()>;
    /// The consents granted now, `(id, kind, who)`: none ends the display.
    fn show(&self, granted: Vec<(u32, u32, String)>) -> zbus::Result<()>;
}

/// An error of the other side, as the protocol error it was.
pub fn to_proto(e: zbus::Error) -> Error {
    if let zbus::Error::MethodError(name, msg, _) = &e {
        let msg = msg.clone().unwrap_or_default();
        if let Some(kind) = name.as_str().strip_prefix("fr.ameleo.Agent.Error.") {
            return match kind {
                "SessionLocked" => Error::SessionLocked(msg),
                "NotEnoughSpace" => Error::NotEnoughSpace(msg),
                "InvalidArgument" => Error::InvalidArgument(msg),
                "NotFound" => Error::NotFound(msg),
                "NoData" => Error::NoData(msg),
                _ => Error::Failed(msg),
            };
        }
    }
    Error::Failed(e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn errors_keep_their_kind() {
        // Round trip through a real p2p connection is covered by the
        // daemon tests; here, a plain error that is not ours.
        let e = to_proto(zbus::Error::Failure("boom".into()));
        assert!(matches!(e, Error::Failed(m) if m.contains("boom")));
    }
}
