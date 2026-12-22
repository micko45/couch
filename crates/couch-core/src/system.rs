//! Linux System Integration (R18, R19):
//! - Idle & sleep inhibition via `org.freedesktop.login1.Manager.Inhibit` (verifiable with `systemd-inhibit --list`)
//! - Suspend/Resume monitor via `org.freedesktop.login1.Manager.PrepareForSleep` D-Bus signal

use anyhow::Result;
use std::sync::{Arc, Mutex};
use zbus::zvariant::OwnedFd;
use zbus::Connection;

/// Holds an active `org.freedesktop.login1` inhibitor file descriptor.
/// Dropping the guard releases the inhibitor automatically.
#[derive(Clone, Default)]
pub struct IdleInhibitor {
    fd: Arc<Mutex<Option<OwnedFd>>>,
}

impl IdleInhibitor {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn is_active(&self) -> bool {
        self.fd.lock().map(|g| g.is_some()).unwrap_or(false)
    }

    /// Acquire `idle:sleep` inhibit lock via `org.freedesktop.login1`.
    pub async fn acquire(&self, reason: &str) -> Result<()> {
        if self.is_active() {
            return Ok(());
        }
        let conn = Connection::system().await?;
        let proxy = zbus::Proxy::new(
            &conn,
            "org.freedesktop.login1",
            "/org/freedesktop/login1",
            "org.freedesktop.login1.Manager",
        )
        .await?;
        let fd: OwnedFd = proxy
            .call(
                "Inhibit",
                &("idle:sleep", "Couch IPTV", reason, "block"),
            )
            .await?;
        *self.fd.lock().unwrap() = Some(fd);
        Ok(())
    }

    /// Release the inhibitor lock.
    pub fn release(&self) {
        if let Ok(mut guard) = self.fd.lock() {
            *guard = None;
        }
    }
}

/// Spawn a background tokio task that listens to `org.freedesktop.login1.Manager.PrepareForSleep`
/// and invokes `on_resume()` whenever the system wakes from suspend (`starting == false`) (R19).
pub fn spawn_resume_monitor<F>(on_resume: F)
where
    F: Fn() + Send + Sync + 'static,
{
    tokio::spawn(async move {
        let Ok(conn) = Connection::system().await else {
            tracing::warn!("Could not connect to system D-Bus for PrepareForSleep monitor");
            return;
        };
        let Ok(proxy) = zbus::Proxy::new(
            &conn,
            "org.freedesktop.login1",
            "/org/freedesktop/login1",
            "org.freedesktop.login1.Manager",
        )
        .await
        else {
            return;
        };
        let Ok(mut stream) = proxy.receive_signal("PrepareForSleep").await else {
            return;
        };
        use futures_util::StreamExt;
        while let Some(msg) = stream.next().await {
            if let Ok(going_to_sleep) = msg.body().deserialize::<bool>() {
                if !going_to_sleep {
                    tracing::info!("System resumed from suspend (PrepareForSleep=false)");
                    on_resume();
                }
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn logind_inhibit_acquires_and_releases_cleanly() {
        let inhib = IdleInhibitor::new();
        // On Ubuntu desktop with systemd-logind, this should succeed; if running in a minimal
        // container without system D-Bus, we handle gracefully without panicking.
        match inhib.acquire("Unit test playback").await {
            Ok(()) => {
                assert!(inhib.is_active());
                inhib.release();
                assert!(!inhib.is_active());
            }
            Err(e) => {
                eprintln!("Skipping logind inhibit assertion (no system bus): {}", e);
            }
        }
    }
}
