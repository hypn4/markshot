//! `ScreenCast` positions are in the desktop compositor's logical space, not
//! necessarily the space of a forwarded X server or a nested compositor.
//! An active local login1 session is necessary but cannot identify the
//! portal's actual compositor. Verify a public challenge on the live stream
//! through this same watched surface before showing any private pixels.
//! <https://www.freedesktop.org/software/systemd/man/latest/org.freedesktop.login1.html>

use std::env;
use std::fs;
use std::os::unix::fs::{FileTypeExt, MetadataExt};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};

use ashpd::zbus::{self, Connection, OwnedObjectPath, Proxy};
use markshot::image_io::SourceImage;

use super::{Meta, Proof, Region, Result, Space, StreamInfo, bounded, wayland, x11};

const UNVERIFIED: &str =
    "cannot verify the portal's local desktop; use --region with --allow-prompt";

fn local_display(s: &str) -> Option<&str> {
    let n = s.strip_prefix(':')?;
    let n = n.strip_suffix(".0").unwrap_or(n);
    (!n.is_empty() && n.bytes().all(|b| b.is_ascii_digit())).then_some(n)
}

fn same_display(requested: &str, desktop: &str) -> bool {
    local_display(requested).is_some_and(|id| local_display(desktop) == Some(id))
}

#[derive(Debug, PartialEq, Eq)]
enum Endpoint {
    X11(String),
    Wayland {
        socket: PathBuf,
        device: u64,
        inode: u64,
    },
}

fn wayland_endpoint(runtime: &Path, requested: &Path) -> Result<Endpoint> {
    let socket = runtime.join(requested);
    if socket.parent() != Some(runtime) {
        return Err(UNVERIFIED.into());
    }
    let meta = fs::symlink_metadata(&socket).map_err(|_| UNVERIFIED)?;
    if !meta.file_type().is_socket() {
        return Err(UNVERIFIED.into());
    }
    Ok(Endpoint::Wayland {
        socket,
        device: meta.dev(),
        inode: meta.ino(),
    })
}

async fn desktop() -> zbus::Result<Option<Endpoint>> {
    let bus = Connection::system().await?;
    let user = Proxy::new(
        &bus,
        "org.freedesktop.login1",
        "/org/freedesktop/login1/user/self",
        "org.freedesktop.login1.User",
    )
    .await?;
    let (id, path): (String, OwnedObjectPath) = user.get_property("Display").await?;
    let runtime: String = user.get_property("RuntimePath").await?;
    if id.is_empty()
        || env::var("XDG_SESSION_ID").as_deref() != Ok(id.as_str())
        || env::var("XDG_RUNTIME_DIR").as_deref() != Ok(runtime.as_str())
        || env::var_os("WAYLAND_SOCKET").is_some()
        || env::var("DBUS_SESSION_BUS_ADDRESS")
            .is_ok_and(|address| address != format!("unix:path={runtime}/bus"))
    {
        return Ok(None);
    }
    let session = Proxy::new(
        &bus,
        "org.freedesktop.login1",
        path,
        "org.freedesktop.login1.Session",
    )
    .await?;
    let kind: String = session.get_property("Type").await?;
    if env::var("XDG_SESSION_TYPE").as_deref() != Ok(kind.as_str())
        || !session.get_property::<bool>("Active").await?
        || session.get_property::<bool>("Remote").await?
        || session.get_property::<bool>("LockedHint").await?
    {
        return Ok(None);
    }
    match (kind.as_str(), env::var_os("WAYLAND_DISPLAY")) {
        ("x11", None) => {
            let display: String = session.get_property("Display").await?;
            Ok(env::var("DISPLAY")
                .ok()
                .filter(|s| same_display(s, &display))
                .map(Endpoint::X11))
        }
        ("wayland", Some(socket)) => {
            Ok(wayland_endpoint(Path::new(&runtime), Path::new(&socket)).ok())
        }
        _ => Ok(None),
    }
}

fn endpoint() -> Result<Endpoint> {
    bounded(async {
        desktop()
            .await
            .map_err(|_| UNVERIFIED)?
            .ok_or_else(|| UNVERIFIED.to_owned())
    })
}

enum Native {
    X11(Box<x11::Watch>),
    Wayland(Box<wayland::Watch>),
}

pub(super) struct Watch {
    endpoint: Endpoint,
    native: Native,
}

pub(super) fn watch() -> Result<Watch> {
    let endpoint = endpoint()?;
    let native = match &endpoint {
        Endpoint::X11(display) => Native::X11(Box::new(x11::watch(display)?)),
        Endpoint::Wayland { socket, .. } => {
            let connection = UnixStream::connect(socket).map_err(|_| UNVERIFIED)?;
            if wayland_endpoint(socket.parent().ok_or(UNVERIFIED)?, socket)? != endpoint {
                return Err(UNVERIFIED.into());
            }
            Native::Wayland(Box::new(wayland::watch(connection)?))
        }
    };
    Ok(Watch { endpoint, native })
}

impl Watch {
    // Recheck the authority after the picker, before showing anything. The
    // adapter also checks every queued event on the original connection.
    pub(super) fn verify(&self) -> Result<Space> {
        if endpoint()? != self.endpoint {
            return Err(UNVERIFIED.into());
        }
        Ok(match &self.native {
            Native::X11(_) => Space::X11,
            Native::Wayland(_) => Space::Wayland,
        })
    }

    pub(super) fn overlay(
        self,
        info: &StreamInfo,
        meta: &Meta,
        image: &SourceImage,
        live: &dyn Fn() -> Result<()>,
        proof: &Proof,
    ) -> Result<Region> {
        match self.native {
            Native::X11(watch) => x11::overlay(*watch, info, meta, image, live, proof),
            Native::Wayland(watch) => wayland::overlay(*watch, info, meta, image, live, proof),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reject_forwarded_or_different_x_servers() {
        assert!(same_display(":7.0", ":7"));
        assert!(!same_display(":7.1", ":7"));
        assert!(!same_display(":8", ":7"));
        assert!(!same_display("localhost:7", "localhost:7"));
        assert!(!same_display(":", ":"));
    }

    #[test]
    fn reject_redirected_or_replaced_wayland_socket() -> Result<()> {
        use std::os::unix::net::UnixListener;

        let runtime = tempfile::tempdir().map_err(|e| e.to_string())?;
        let socket = runtime.path().join("primary.sock");
        let _first = UnixListener::bind(&socket).map_err(|e| e.to_string())?;
        let other = runtime.path().join("redirect");
        std::os::unix::fs::symlink(&socket, &other).map_err(|e| e.to_string())?;
        let endpoint = |requested: &Path| wayland_endpoint(runtime.path(), requested);
        assert!(endpoint(&other).is_err());
        let verified = endpoint(Path::new("primary.sock"))?;
        fs::remove_file(&socket).map_err(|e| e.to_string())?;
        let _replacement = UnixListener::bind(&socket).map_err(|e| e.to_string())?;
        assert_ne!(verified, endpoint(&socket)?);
        Ok(())
    }
}
