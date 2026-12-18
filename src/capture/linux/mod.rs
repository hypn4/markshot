//! Portal consent is per invocation, never a display number or repeat identity.

use std::cell::RefCell;
use std::pin::pin;
use std::sync::Arc;
use std::task::{Context, Poll, Wake, Waker};
use std::thread;
use std::time::{Duration, Instant};

use ashpd::desktop::screencast::{
    CursorMode, OpenPipeWireRemoteOptions, Screencast, SelectSourcesOptions, SourceType,
    StartCastOptions,
};
use ashpd::desktop::{CreateSessionOptions, PersistMode, Session};
use ashpd::zbus::{connection, proxy::OwnerChangedStream};
use futures_lite::future::{block_on, or, poll_once};
use futures_lite::stream::{Stream, StreamExt};

use super::{Meta, Mode, Record, Region, Request, Result, Rotation, Shot, frame};

mod pipewire;
mod pixels;
mod proof;
mod spa;
mod space;
mod wayland;
mod x11;

use proof::Proof;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Space {
    X11,
    Wayland,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct StreamInfo {
    space: Space,
    position: [i32; 2],
    size: [u32; 2],
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct Output {
    id: u32,
    space: Space,
    position: [i32; 2],
    size: [u32; 2],
}

fn authorize(req: &Request) -> Result<()> {
    if req.display.is_some() {
        return Err("Linux monitor selection belongs to the portal; omit --display".into());
    }
    match req.mode {
        Mode::Repeat => Err("Linux --repeat requires a live approved session".into()),
        Mode::Region(_) if !req.allow_prompt => {
            Err("Linux --region requires --allow-prompt".into())
        }
        Mode::Drag if req.allow_prompt => Err("--allow-prompt requires --region".into()),
        Mode::Drag | Mode::Region(_) => Ok(()),
    }
}

fn bind(stream: &StreamInfo, outputs: &[Output]) -> Result<Output> {
    const UNVERIFIED: &str = "cannot verify exclusive placement on the approved monitor";
    let target = outputs
        .iter()
        .find(|out| out.position == stream.position && out.size == stream.size)
        .ok_or(UNVERIFIED)?;
    for out in outputs {
        if out.space != stream.space || out.size.contains(&0) {
            return Err(UNVERIFIED.into());
        }
        // Reject clones and partial overlaps too: even a unique rectangle
        // might expose part of the preview on another physical output.
        if !std::ptr::eq(out, target)
            && (out.id == target.id
                || (0..2).all(|axis| {
                    let delta = i64::from(out.position[axis]) - i64::from(target.position[axis]);
                    delta < i64::from(target.size[axis]) && -delta < i64::from(out.size[axis])
                }))
        {
            return Err(UNVERIFIED.into());
        }
    }
    Ok(*target)
}

fn scale([w, h]: [u32; 2], logical: Option<[u32; 2]>) -> Option<f64> {
    let [lw, lh] = logical?;
    (lw != 0 && lh != 0 && u64::from(w) * u64::from(lh) == u64::from(h) * u64::from(lw))
        .then(|| f64::from(w) / f64::from(lw))
}

// Only the user's picker interaction is allowed to wait indefinitely.
// The async-io transport drives I/O independently of this waiting thread.
const RPC_TIMEOUT: Duration = Duration::from_secs(5);
const CLOSED: &str = "ScreenCast session closed or portal owner changed";

struct Waiter(thread::Thread);

impl Wake for Waiter {
    fn wake(self: Arc<Self>) {
        self.0.unpark();
    }
}

fn bounded<T>(operation: impl Future<Output = Result<T>>) -> Result<T> {
    let deadline = Instant::now() + RPC_TIMEOUT;
    let waker = Waker::from(Arc::new(Waiter(thread::current())));
    let mut cx = Context::from_waker(&waker);
    let mut operation = pin!(operation);
    loop {
        if let Poll::Ready(result) = operation.as_mut().poll(&mut cx) {
            return result;
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err("desktop service timed out".into());
        }
        thread::park_timeout(remaining);
    }
}

fn portal_error(e: &ashpd::Error) -> String {
    format!("ScreenCast portal: {e}")
}

// A proxy follows a replacement owner of the well-known name. The original
// grant does not: any transition (including a new owner) invalidates it.
async fn invalidation(closed: impl Stream, owner: impl Stream) {
    let mut closed = pin!(closed);
    let mut owner = pin!(owner);
    or(
        async {
            let _ = closed.next().await;
        },
        async {
            let _ = owner.next().await;
        },
    )
    .await;
}

async fn guarded<T>(
    lost: impl Future<Output = ()>,
    action: impl Future<Output = Result<T>>,
) -> Result<T> {
    or(
        async {
            lost.await;
            Err(CLOSED.into())
        },
        action,
    )
    .await
}

async fn create_session() -> Result<(Screencast, Session<Screencast>, OwnerChangedStream<'static>)>
{
    // Bound the Start method reply too, not the subsequent user-controlled
    // response signal that ashpd awaits on the same request.
    let bus = connection::Builder::session()
        .method_timeout(RPC_TIMEOUT)
        .build()
        .await
        .map_err(|e| format!("cannot connect to session bus: {e}"))?;
    let portal = Screencast::with_connection(bus)
        .await
        .map_err(|e| portal_error(&e))?;
    let owner = portal
        .receive_owner_changed()
        .await
        .map_err(|e| format!("cannot monitor ScreenCast portal: {e}"))?;
    if portal.version() < 3
        || !portal
            .available_source_types()
            .await
            .map_err(|e| portal_error(&e))?
            .contains(SourceType::MONITOR)
        || !portal
            .available_cursor_modes()
            .await
            .map_err(|e| portal_error(&e))?
            .contains(CursorMode::HIDDEN)
    {
        return Err("ScreenCast portal cannot verify cursor-free monitor capture".into());
    }
    let session = portal
        .create_session(CreateSessionOptions::default())
        .await
        .map_err(|e| portal_error(&e))?;
    Ok((portal, session, owner))
}

async fn select(portal: &Screencast, session: &Session<Screencast>) -> Result<()> {
    let mut options = SelectSourcesOptions::default()
        .set_sources(SourceType::MONITOR)
        .set_multiple(false)
        .set_cursor_mode(CursorMode::HIDDEN);
    // v3 has no persistence; v4+ can explicitly disable it.
    if portal.version() >= 4 {
        options = options.set_persist_mode(PersistMode::DoNot);
    }
    portal
        .select_sources(session, options)
        .await
        .map_err(|e| portal_error(&e))?
        .response()
        .map_err(|e| portal_error(&e))
}

fn capture(
    portal: &Screencast,
    session: &Session<Screencast>,
    owner: &mut OwnerChangedStream<'_>,
    region: Option<Region>,
) -> Result<Shot> {
    let closed = bounded(async { session.receive_closed().await.map_err(|e| portal_error(&e)) })?;
    let mut lost = pin!(invalidation(closed, owner));
    // Hold this exact connection and its queued topology notifications from
    // before authorization. Re-enumerating after Start would miss a swap.
    let watch = if region.is_none() {
        Some(space::watch()?)
    } else {
        None
    };
    bounded(guarded(lost.as_mut(), select(portal, session)))?;
    let response = block_on(guarded(lost.as_mut(), async {
        portal
            .start(session, None, StartCastOptions::default())
            .await
            .map_err(|e| portal_error(&e))?
            .response()
            .map_err(|e| portal_error(&e))
    }))?;
    let [stream] = response.streams() else {
        return Err("expected exactly one approved monitor".into());
    };
    let node = stream.pipe_wire_node_id();
    if stream.source_type() != Some(SourceType::MONITOR) || node == 0 || node == u32::MAX {
        return Err("ScreenCast portal did not supply a monitor stream".into());
    }
    let logical = match stream.size() {
        Some((w, h)) if w > 0 && h > 0 => Some([w.unsigned_abs(), h.unsigned_abs()]),
        Some(_) => return Err("invalid portal monitor dimensions".into()),
        None => None,
    };
    let fd = bounded(guarded(lost.as_mut(), async {
        portal
            .open_pipe_wire_remote(session, OpenPipeWireRemoteOptions::default())
            .await
            .map_err(|e| portal_error(&e))
    }))?;
    let lost = RefCell::new(lost);
    let authorized = || {
        if block_on(poll_once(lost.borrow_mut().as_mut())).is_some() {
            Err(CLOSED.into())
        } else {
            Ok(())
        }
    };
    authorized()?;
    pipewire::capture(
        fd,
        node,
        stream.pipewire_serial(),
        region,
        &authorized,
        |frozen, live, proof| {
            let meta = Meta {
                size: frozen.size,
                rotation: frozen.rotation,
                scale: scale(frozen.size, logical),
                number: None,
                stable_id: None,
            };
            let (selection, extent) = match (region, watch, proof) {
                (Some(r), None, None) => (r, r),
                (None, Some(watch), Some(proof)) => {
                    let position = stream
                        .position()
                        .ok_or("portal did not identify the monitor position")?;
                    let info = StreamInfo {
                        space: watch.verify()?,
                        position: position.into(),
                        size: logical.ok_or("portal did not identify the monitor size")?,
                    };
                    live()?;
                    let selection = watch.overlay(&info, &meta, &frozen.image, live, proof)?;
                    proof.require()?;
                    (selection, [0, 0, meta.size[0], meta.size[1]])
                }
                _ => unreachable!("only drag requests need placement"),
            };
            live()?;
            frame::finish(meta, frozen.image, selection, extent)
        },
    )
}

pub(super) fn acquire(req: &Request, _saved: Option<&Record>) -> Result<Shot> {
    authorize(req)?;
    let region = match req.mode {
        Mode::Region(r) => Some(r),
        Mode::Drag => None,
        Mode::Repeat => unreachable!("repeat rejected before constructing the portal"),
    };
    let (portal, session, mut owner) = bounded(create_session())?;
    let result = capture(&portal, &session, &mut owner, region);
    // Always attempt Close, including after denial, cancellation or a failed
    // overlay. Preserve the primary failure and never publish on close error.
    let closed = bounded(guarded(
        async {
            let _ = owner.next().await;
        },
        async { session.close().await.map_err(|e| portal_error(&e)) },
    ));
    let shot = result?;
    closed?;
    Ok(shot)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn portal_policy() -> Result<()> {
        let coordinates = Request {
            mode: Mode::Region([0, 0, 1, 1]),
            display: None,
            allow_prompt: false,
        };
        let repeat = Request {
            mode: Mode::Repeat,
            display: None,
            allow_prompt: true,
        };
        assert!(authorize(&coordinates).is_err());
        assert!(authorize(&repeat).is_err());
        authorize(&Request {
            allow_prompt: true,
            ..coordinates
        })?;
        let mut drag = Request {
            mode: Mode::Drag,
            display: None,
            allow_prompt: false,
        };
        authorize(&drag)?;
        drag.display = Some(1);
        assert!(authorize(&drag).is_err());
        Ok(())
    }

    #[test]
    fn ambiguous_mapping() -> Result<()> {
        let stream = StreamInfo {
            space: Space::Wayland,
            position: [-100, 0],
            size: [100, 80],
        };
        let left = Output {
            id: 7,
            space: Space::Wayland,
            position: [-100, 0],
            size: [100, 80],
        };
        let mut right = Output { id: 8, ..left };
        assert!(bind(&stream, &[left, right]).is_err());
        right.position = [-1, 0];
        assert!(bind(&stream, &[left, right]).is_err());
        right.position = [0, 0];
        assert_eq!(bind(&stream, &[right, left])?, left);
        assert!(bind(&stream, &[right]).is_err());
        assert!(
            bind(
                &stream,
                &[Output {
                    space: Space::X11,
                    ..left
                }]
            )
            .is_err()
        );
        Ok(())
    }

    #[test]
    fn original_owner_loss_wins_over_picker_or_frame() {
        use futures_lite::stream;
        use std::future::{pending, ready};

        let lost = invalidation(stream::pending::<()>(), stream::once(Some("replacement")));
        assert!(block_on(guarded(lost, pending::<Result<()>>())).is_err());
        let closed = invalidation(stream::once(()), stream::pending::<()>());
        assert!(block_on(guarded(closed, ready(Ok(())))).is_err());
        let disconnected = invalidation(stream::pending::<()>(), stream::empty::<()>());
        assert!(block_on(guarded(disconnected, ready(Ok(())))).is_err());
    }

    #[test]
    fn scaled_stream_uses_delivered_pixels() {
        assert_eq!(scale([150, 120], Some([100, 80])), Some(1.5));
        assert_eq!(scale([150, 121], Some([100, 80])), None);
        assert_eq!(scale([150, 120], None), None);
    }
}
