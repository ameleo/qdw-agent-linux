// SPDX-License-Identifier: GPL-3.0-only

//! D-Bus interfaces the daemon serves to the host (see the `proto` crate for
//! the contract). The clipboard and the files go to the session agent of
//! the active user.

use std::sync::Arc;
use std::sync::atomic::Ordering;

use proto::{Error, Result, iface};
use zbus::object_server::SignalEmitter;

use super::agents::Agent;
use super::{CALL_TIMEOUT, ClipCmd, Shared};
use crate::ipc::to_proto;

/// Runs `call` on the active agent, with a timeout.
async fn on_agent<T, F>(
    agent: &Arc<Agent>,
    call: impl FnOnce(crate::ipc::SessionProxy<'static>) -> F,
) -> Result<T>
where
    F: std::future::Future<Output = zbus::Result<T>>,
{
    let proxy = agent.session().await;
    match tokio::time::timeout(CALL_TIMEOUT, call(proxy)).await {
        Ok(res) => res.map_err(to_proto),
        Err(_) => Err(Error::Failed("the session agent did not answer".into())),
    }
}

fn no_agent() -> Error {
    Error::Failed("no session agent for the user in front of the screen".into())
}

pub struct AgentIface(pub Arc<Shared>);

/// `spawn = false`: one call at a time, so that a `Reset` is done before any
/// call that comes after it.
#[zbus::interface(name = "fr.ameleo.Agent1", spawn = false)]
impl AgentIface {
    #[zbus(property)]
    fn version(&self) -> String {
        env!("CARGO_PKG_VERSION").into()
    }

    #[zbus(property)]
    fn channels(&self) -> Vec<String> {
        [iface::CLIPBOARD, iface::FILE_CLIPBOARD, iface::CONSENT]
            .into_iter()
            .map(String::from)
            .collect()
    }

    #[zbus(property)]
    fn session_locked(&self) -> bool {
        self.0.locked.load(Ordering::Relaxed)
    }

    async fn reset(&self) {
        tracing::info!("remote client reset");
        self.0.reset_client().await;
    }
}

pub struct ClipboardIface(pub Arc<Shared>);

#[zbus::interface(name = "fr.ameleo.Agent.Clipboard1")]
impl ClipboardIface {
    fn grab(&self, serial: u32, mimes: Vec<String>) {
        tracing::info!(serial, ?mimes, "host clipboard grab");
        *self.0.host_grab.lock().unwrap() = Some((serial, mimes.clone()));
        let _ = self.0.clip.send(ClipCmd::Grab { serial, mimes });
    }

    fn release(&self) {
        tracing::info!("host clipboard release");
        *self.0.host_grab.lock().unwrap() = None;
        let _ = self.0.clip.send(ClipCmd::Release);
    }

    async fn request(&self, mimes: Vec<String>) -> Result<(String, Vec<u8>)> {
        if self.0.locked.load(Ordering::Relaxed) {
            return Err(Error::SessionLocked("the session is locked".into()));
        }
        let agent = self
            .0
            .current()
            .ok_or_else(|| Error::NoData("no session agent".into()))?;
        let (mime, data) =
            on_agent(&agent, |p| async move { p.clipboard_request(mimes).await }).await?;
        let max = self.0.max_clipboard.load(Ordering::Relaxed);
        if max >= 0 && data.len() > max as usize {
            return Err(Error::InvalidArgument(format!(
                "{} bytes exceed the {max} byte limit",
                data.len()
            )));
        }
        Ok((mime, data))
    }

    #[zbus(property)]
    fn max_size(&self) -> i32 {
        self.0.max_clipboard.load(Ordering::Relaxed)
    }

    #[zbus(property)]
    fn set_max_size(&self, value: i32) {
        self.0.max_clipboard.store(value, Ordering::Relaxed);
    }

    #[zbus(signal)]
    pub async fn grabbed(
        emitter: &SignalEmitter<'_>,
        serial: u32,
        mimes: Vec<String>,
    ) -> zbus::Result<()>;

    #[zbus(signal)]
    pub async fn released(emitter: &SignalEmitter<'_>) -> zbus::Result<()>;
}

pub struct FileClipboardIface(pub Arc<Shared>);

/// Files copied in the guest: served by the active session agent.
#[zbus::interface(name = "fr.ameleo.Agent.FileClipboard1")]
impl FileClipboardIface {
    async fn lock_clip_data(&self, clip_data_id: u32) -> Result<()> {
        tracing::debug!(clip_data_id, "lock clip data");
        let agent = self.0.current().ok_or_else(no_agent)?;
        on_agent(
            &agent,
            |p| async move { p.lock_clip_data(clip_data_id).await },
        )
        .await
    }

    async fn unlock_clip_data(&self, clip_data_id: u32) -> Result<()> {
        tracing::debug!(clip_data_id, "unlock clip data");
        let agent = self.0.current().ok_or_else(no_agent)?;
        on_agent(
            &agent,
            |p| async move { p.unlock_clip_data(clip_data_id).await },
        )
        .await
    }

    async fn file_contents(
        &self,
        lindex: i32,
        flags: u32,
        position: u64,
        requested: u32,
        clip_data_id: u32,
        has_clip_data_id: bool,
    ) -> Result<Vec<u8>> {
        if self.0.locked.load(Ordering::Relaxed) {
            return Err(Error::SessionLocked("the session is locked".into()));
        }
        let agent = self.0.current().ok_or_else(no_agent)?;
        let t = std::time::Instant::now();
        let res = on_agent(&agent, |p| async move {
            p.file_contents(
                lindex,
                flags,
                position,
                requested,
                clip_data_id,
                has_clip_data_id,
            )
            .await
        })
        .await;
        match &res {
            Ok(d) => {
                tracing::debug!(lindex, flags, position, requested, bytes = d.len(), took = ?t.elapsed(), "guest file contents served")
            }
            Err(e) => tracing::warn!(
                lindex,
                flags,
                position,
                requested,
                "guest file contents failed: {e}"
            ),
        }
        res
    }
}

pub struct ConsentIface(pub Arc<Shared>);

/// The user's consent before someone views or controls the session: see
/// [`super::consent`].
#[zbus::interface(name = "fr.ameleo.Agent.Consent1")]
impl ConsentIface {
    fn ask(&self, id: u32, kind: u32, who: String) -> Result<()> {
        super::consent::ask(&self.0, id, kind, who)
    }

    fn end(&self, id: u32) {
        super::consent::end(&self.0, id);
    }
}
