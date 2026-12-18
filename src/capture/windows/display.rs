//! Joins the current desktop paths to DXGI outputs without persisting display handles.

use std::sync::{Arc, Mutex, PoisonError};

use windows::Devices::Display::Core::{
    DisplayManager, DisplayManagerChangedEventArgs, DisplayManagerDisabledEventArgs,
    DisplayManagerEnabledEventArgs, DisplayManagerOptions,
    DisplayManagerPathsFailedOrInvalidatedEventArgs,
};
use windows::Devices::Display::{DisplayMonitor, DisplayMonitorDescriptorKind};
use windows::Foundation::TypedEventHandler;
use windows::Win32::Devices::Display::{
    DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME, DISPLAYCONFIG_DEVICE_INFO_GET_TARGET_NAME,
    DISPLAYCONFIG_DEVICE_INFO_HEADER, DISPLAYCONFIG_MODE_INFO, DISPLAYCONFIG_PATH_INFO,
    DISPLAYCONFIG_SOURCE_DEVICE_NAME, DISPLAYCONFIG_TARGET_DEVICE_NAME, DisplayConfigGetDeviceInfo,
    GetDisplayConfigBufferSizes, QDC_ONLY_ACTIVE_PATHS, QueryDisplayConfig,
};
use windows::Win32::Foundation::{HWND, LPARAM, LUID, POINT, RECT, WIN32_ERROR, WPARAM};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709, DXGI_MODE_ROTATION_IDENTITY,
    DXGI_MODE_ROTATION_ROTATE90, DXGI_MODE_ROTATION_ROTATE180, DXGI_MODE_ROTATION_ROTATE270,
};
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory1, DXGI_ERROR_NOT_FOUND, DXGI_OUTPUT_DESC1, IDXGIAdapter, IDXGIFactory4,
    IDXGIOutput6,
};
use windows::Win32::Graphics::Gdi::{
    HMONITOR, MONITOR_DEFAULTTONULL, MonitorFromPoint, MonitorFromWindow,
};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DestroyWindow, GetCursorPos, GetWindowThreadProcessId, PostThreadMessageW,
    WM_APP, WS_DISABLED, WS_EX_TOOLWINDOW, WS_POPUP,
};
use windows::core::{HSTRING, Interface, RuntimeType, w};

use super::super::{Display, Meta, Result, Rotation};
use super::win;

// A display-stack restart must not reauthorize the old frame, even if the
// display bounds and the HMONITOR are unchanged.
enum WatchState {
    Starting,
    Watching,
    Lost,
    Stopped,
}

impl WatchState {
    fn valid(&self) -> bool {
        matches!(self, Self::Starting | Self::Watching)
    }

    // The first Enabled belongs to Start. All subsequent transitions are fatal.
    fn notify(&mut self, enabled: bool) -> bool {
        if !self.valid() {
            return false;
        }
        if enabled && matches!(self, Self::Starting) {
            *self = Self::Watching;
            false
        } else {
            *self = Self::Lost;
            true
        }
    }
}

/// Observes topology changes without acquiring ownership of any display target.
pub(super) struct PathWatch {
    manager: DisplayManager,
    state: Arc<Mutex<WatchState>>,
    enabled: i64,
    disabled: i64,
    changed: i64,
    invalidated: i64,
}

impl PathWatch {
    pub fn start(hwnd: HWND) -> Result<Self> {
        let thread = unsafe { GetWindowThreadProcessId(hwnd, None) };
        if thread == 0 {
            return Err("cannot identify capture preview thread".into());
        }
        let manager = win(DisplayManager::Create(DisplayManagerOptions::None))?;
        let state = Arc::new(Mutex::new(WatchState::Starting));
        // Start requires subscriptions to all four events before it can arm.
        let enabled = win(
            manager.Enabled(&notification::<DisplayManagerEnabledEventArgs>(
                &state, thread, true,
            )),
        )?;
        let disabled = win(
            manager.Disabled(&notification::<DisplayManagerDisabledEventArgs>(
                &state, thread, false,
            )),
        )?;
        let changed = win(
            manager.Changed(&notification::<DisplayManagerChangedEventArgs>(
                &state, thread, false,
            )),
        )?;
        let invalidated = win(manager.PathsFailedOrInvalidated(&notification::<
            DisplayManagerPathsFailedOrInvalidatedEventArgs,
        >(&state, thread, false)))?;
        let watch = Self {
            manager,
            state,
            enabled,
            disabled,
            changed,
            invalidated,
        };
        win(watch.manager.Start())?;
        Ok(watch)
    }

    pub fn check(&self) -> Result<()> {
        if !self
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .valid()
        {
            return Err("Windows display configuration changed during selection".into());
        }
        Ok(())
    }
}

fn notification<T: RuntimeType + 'static>(
    state: &Arc<Mutex<WatchState>>,
    thread: u32,
    enabled: bool,
) -> TypedEventHandler<DisplayManager, T> {
    let state = Arc::clone(state);
    TypedEventHandler::new(move |_, _| {
        let mut current = state.lock().unwrap_or_else(PoisonError::into_inner);
        if current.notify(enabled) {
            // Wake an idle pump. A busy pump also checks the latch directly
            // before every presentation and on every retrieved message.
            unsafe { PostThreadMessageW(thread, WM_APP, WPARAM(0), LPARAM(0)) }?;
        }
        Ok(())
    })
}

impl Drop for PathWatch {
    fn drop(&mut self) {
        // Stop raises Disabled synchronously. Disarm first, outside Stop's call,
        // and wait for any in-flight notification to finish posting.
        *self.state.lock().unwrap_or_else(PoisonError::into_inner) = WatchState::Stopped;
        let _ = self.manager.Stop();
        let _ = self.manager.RemoveEnabled(self.enabled);
        let _ = self.manager.RemoveDisabled(self.disabled);
        let _ = self.manager.RemoveChanged(self.changed);
        let _ = self
            .manager
            .RemovePathsFailedOrInvalidated(self.invalidated);
        let _ = self.manager.Close();
    }
}

#[derive(PartialEq, Eq)]
struct Path {
    adapter: LUID,
    name: [u16; 32],
    interface: HSTRING,
}

pub(super) struct Monitor {
    pub factory: IDXGIFactory4,
    pub adapter: IDXGIAdapter,
    pub output: IDXGIOutput6,
    pub dpi: u32,
    path: Path,
    desc: DXGI_OUTPUT_DESC1,
    identity: Option<String>,
}

impl Monitor {
    pub fn handle(&self) -> HMONITOR {
        self.desc.Monitor
    }

    pub fn bounds(&self) -> RECT {
        self.desc.DesktopCoordinates
    }

    pub fn current(&self) -> Result<()> {
        if !unsafe { self.factory.IsCurrent() }.as_bool() {
            return Err("Windows display configuration changed".into());
        }
        let desc = win(unsafe { self.output.GetDesc1() })?;
        if !desc.AttachedToDesktop.as_bool()
            || desc.Monitor != self.handle()
            || desc.DeviceName != self.desc.DeviceName
            || desc.DesktopCoordinates != self.bounds()
            || desc.Rotation != self.desc.Rotation
        {
            return Err("Windows display mapping lost".into());
        }
        if desc.ColorSpace != DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709 {
            return Err("Windows capture requires an SDR display".into());
        }
        Ok(())
    }

    pub fn verify_path(&self) -> Result<()> {
        let paths = active_paths()?;
        if !paths.contains(&self.path) {
            return Err("Windows display connection changed".into());
        }
        Ok(())
    }

    pub fn verify(&self) -> Result<()> {
        self.current()?;
        self.verify_path()?;
        if stable_id(&self.path.interface) != self.identity
            || effective_dpi(&self.desc)? != self.dpi
        {
            return Err("Windows display identity or scale changed".into());
        }
        Ok(())
    }
}

pub(super) fn enumerate(use_pointer: bool) -> Result<(Vec<Display>, Vec<Monitor>)> {
    let factory: IDXGIFactory4 = win(unsafe { CreateDXGIFactory1() })?;
    let pointer = if use_pointer {
        let mut point = POINT::default();
        unsafe { GetCursorPos(&raw mut point) }
            .ok()
            .map(|()| unsafe { MonitorFromPoint(point, MONITOR_DEFAULTTONULL) })
    } else {
        None
    };
    let paths = active_paths()?;
    let mut displays = Vec::with_capacity(paths.len());
    let mut monitors = Vec::with_capacity(paths.len());
    for path in paths {
        let adapter: IDXGIAdapter = win(unsafe { factory.EnumAdapterByLuid(path.adapter) })?;
        let (output, desc) = output_for(&adapter, &path.name)?;
        let bounds = desc.DesktopCoordinates;
        let origin = [bounds.left, bounds.top];
        let rotation = match desc.Rotation {
            DXGI_MODE_ROTATION_IDENTITY => Rotation::R0,
            DXGI_MODE_ROTATION_ROTATE90 => Rotation::R90,
            DXGI_MODE_ROTATION_ROTATE180 => Rotation::R180,
            DXGI_MODE_ROTATION_ROTATE270 => Rotation::R270,
            _ => return Err("unknown Windows display rotation".into()),
        };
        if bounds.right <= bounds.left || bounds.bottom <= bounds.top {
            return Err("invalid Windows display bounds".into());
        }
        let dpi = effective_dpi(&desc)?;
        let identity = stable_id(&path.interface);
        displays.push(Display {
            meta: Meta {
                size: [
                    bounds.right.abs_diff(bounds.left),
                    bounds.bottom.abs_diff(bounds.top),
                ],
                rotation,
                stable_id: identity.clone(),
                number: None,
                scale: Some(f64::from(dpi) / 96.0),
            },
            primary: origin == [0, 0],
            pointer: pointer == Some(desc.Monitor),
            origin,
        });
        monitors.push(Monitor {
            factory: factory.clone(),
            adapter,
            output,
            desc,
            dpi,
            path,
            identity,
        });
    }
    Ok((displays, monitors))
}

fn output_for(
    adapter: &IDXGIAdapter,
    name: &[u16; 32],
) -> Result<(IDXGIOutput6, DXGI_OUTPUT_DESC1)> {
    let mut found = None;
    for index in 0.. {
        let item = unsafe { adapter.EnumOutputs(index) };
        if matches!(&item, Err(e) if e.code() == DXGI_ERROR_NOT_FOUND) {
            break;
        }
        let output: IDXGIOutput6 = win(win(item)?.cast())?;
        let desc = win(unsafe { output.GetDesc1() })?;
        if desc.AttachedToDesktop.as_bool() && desc.DeviceName == *name {
            if found.is_some() || desc.Monitor.is_invalid() {
                return Err("ambiguous Windows display output".into());
            }
            found = Some((output, desc));
        }
    }
    found.ok_or_else(|| "missing Windows display output".into())
}

// GetDpiForMonitor is not DPI-aware. A hidden, per-monitor-aware window reads
// the effective DPI without changing focus or displaying a preview.
fn effective_dpi(desc: &DXGI_OUTPUT_DESC1) -> Result<u32> {
    let rect = desc.DesktopCoordinates;
    let window = win(unsafe {
        CreateWindowExW(
            WS_EX_TOOLWINDOW,
            w!("STATIC"),
            w!(""),
            WS_POPUP | WS_DISABLED,
            rect.left,
            rect.top,
            1,
            1,
            None,
            None,
            None,
            None,
        )
    })?;
    let dpi = unsafe { GetDpiForWindow(window) };
    let monitor = unsafe { MonitorFromWindow(window, MONITOR_DEFAULTTONULL) };
    win(unsafe { DestroyWindow(window) })?;
    if dpi == 0 || monitor != desc.Monitor {
        return Err("cannot verify Windows display DPI".into());
    }
    Ok(dpi)
}

fn active_paths() -> Result<Vec<Path>> {
    let mut count = 0;
    let mut modes = 0;
    win(unsafe {
        GetDisplayConfigBufferSizes(QDC_ONLY_ACTIVE_PATHS, &raw mut count, &raw mut modes).ok()
    })?;
    if count == 0 {
        return Err("no active Windows display".into());
    }
    let mut paths = vec![DISPLAYCONFIG_PATH_INFO::default(); count as usize];
    let mut info = vec![DISPLAYCONFIG_MODE_INFO::default(); modes as usize];
    win(unsafe {
        QueryDisplayConfig(
            QDC_ONLY_ACTIVE_PATHS,
            &raw mut count,
            paths.as_mut_ptr(),
            &raw mut modes,
            info.as_mut_ptr(),
            None,
        )
        .ok()
    })?;
    let mut active = Vec::with_capacity(count as usize);
    for path in &paths[..count as usize] {
        let source = path.sourceInfo;
        let target = path.targetInfo;
        let mut source_name = DISPLAYCONFIG_SOURCE_DEVICE_NAME {
            header: DISPLAYCONFIG_DEVICE_INFO_HEADER {
                r#type: DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME,
                size: u32::try_from(size_of::<DISPLAYCONFIG_SOURCE_DEVICE_NAME>())
                    .map_err(|_| "invalid Windows source info size")?,
                adapterId: source.adapterId,
                id: source.id,
            },
            ..Default::default()
        };
        let mut target_name = DISPLAYCONFIG_TARGET_DEVICE_NAME {
            header: DISPLAYCONFIG_DEVICE_INFO_HEADER {
                r#type: DISPLAYCONFIG_DEVICE_INFO_GET_TARGET_NAME,
                size: u32::try_from(size_of::<DISPLAYCONFIG_TARGET_DEVICE_NAME>())
                    .map_err(|_| "invalid Windows target info size")?,
                adapterId: target.adapterId,
                id: target.id,
            },
            ..Default::default()
        };
        // Both requests are repr(C) structures with a leading header. Pass a
        // pointer derived from the whole buffer, not just its header field.
        for request in [
            (&raw mut source_name).cast::<DISPLAYCONFIG_DEVICE_INFO_HEADER>(),
            (&raw mut target_name).cast(),
        ] {
            let code = unsafe { DisplayConfigGetDeviceInfo(request) };
            win(WIN32_ERROR(code.cast_unsigned()).ok())?;
        }
        let name = source_name.viewGdiDeviceName;
        let device = target_name.monitorDevicePath;
        let len = device.iter().position(|&c| c == 0).unwrap_or(device.len());
        let interface = HSTRING::from_wide(&device[..len]);
        if !target.targetAvailable.as_bool()
            || interface.is_empty()
            || active
                .iter()
                .any(|p: &Path| p.name == name || p.interface == interface)
        {
            return Err("missing or mirrored Windows display mapping".into());
        }
        active.push(Path {
            adapter: source.adapterId,
            name,
            interface,
        });
    }
    Ok(active)
}

fn stable_id(interface: &HSTRING) -> Option<String> {
    let monitor = DisplayMonitor::FromInterfaceIdAsync(interface)
        .ok()?
        .join()
        .ok()?;
    let descriptor = monitor
        .GetDescriptor(DisplayMonitorDescriptorKind::Edid)
        .ok()?;
    edid_id(descriptor.as_slice())
}

// A path can be reused by a replacement panel. Only persist a physical
// manufacturer/product/serial tuple, never a port number, GDI name or handle.
fn edid_id(bytes: &[u8]) -> Option<String> {
    let base = bytes.get(..128)?;
    if base[..8] != [0, 255, 255, 255, 255, 255, 255, 0]
        || base.iter().fold(0_u8, |sum, b| sum.wrapping_add(*b)) != 0
    {
        return None;
    }
    let vendor = u16::from_be_bytes([base[8], base[9]]);
    let model = u16::from_le_bytes([base[10], base[11]]);
    let serial = u32::from_le_bytes(base[12..16].try_into().ok()?);
    if matches!(vendor, 0 | u16::MAX) || matches!(serial, 0 | u32::MAX) {
        return None;
    }
    Some(format!("edid:{vendor:04x}:{model:04x}:{serial:08x}"))
}

#[cfg(test)]
mod tests {
    use super::{WatchState, edid_id};

    #[test]
    fn a_display_change_cannot_be_undone_by_reenable_or_shutdown() {
        let mut state = WatchState::Starting;
        assert!(!state.notify(true));
        assert!(state.valid());
        assert!(state.notify(false));
        assert!(!state.valid());
        assert!(!state.notify(true));
        assert!(!state.valid());

        let mut startup = WatchState::Starting;
        assert!(startup.notify(false));
        assert!(!startup.notify(true));
        assert!(!startup.valid());

        let mut stopped = WatchState::Stopped;
        assert!(!stopped.notify(false));
        assert!(!stopped.valid());
    }

    #[test]
    fn same_model_requires_a_valid_distinct_serial() {
        fn descriptor(serial: u32) -> [u8; 128] {
            let mut data = [0_u8; 128];
            data[..12].copy_from_slice(&[0, 255, 255, 255, 255, 255, 255, 0, 4, 67, 2, 0]);
            data[12..16].copy_from_slice(&serial.to_le_bytes());
            data[127] = data[..127].iter().fold(0_u8, |sum, b| sum.wrapping_sub(*b));
            data
        }
        assert_eq!(edid_id(&descriptor(0)), None);
        assert_eq!(edid_id(&descriptor(u32::MAX)), None);
        assert!(edid_id(&descriptor(10)).is_some());
        assert_ne!(edid_id(&descriptor(10)), edid_id(&descriptor(11)));
        let mut corrupt = descriptor(10);
        corrupt[12] ^= 1;
        assert_eq!(edid_id(&corrupt), None);
    }
}
