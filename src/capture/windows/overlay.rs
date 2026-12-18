//! A borderless, per-monitor-aware window with a DXGI output-restricted swap chain.

use markshot::image_io::SourceImage;
use tiny_skia::Pixmap;
use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, S_OK, WPARAM};
use windows::Win32::Graphics::Direct3D11::ID3D11Texture2D;
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_ALPHA_MODE_IGNORE, DXGI_FORMAT_R8G8B8A8_UNORM, DXGI_SAMPLE_DESC,
};
use windows::Win32::Graphics::Dxgi::{
    DXGI_MWA_NO_ALT_ENTER, DXGI_PRESENT_PARAMETERS, DXGI_PRESENT_RESTRICT_TO_OUTPUT,
    DXGI_SCALING_NONE, DXGI_SWAP_CHAIN_DESC1, DXGI_SWAP_EFFECT_FLIP_DISCARD,
    DXGI_USAGE_RENDER_TARGET_OUTPUT, IDXGISwapChain1,
};
use windows::Win32::Graphics::Gdi::{MONITOR_DEFAULTTONULL, MonitorFromWindow};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::{
    AreDpiAwarenessContextsEqual, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, GetDpiForWindow,
    GetWindowDpiAwarenessContext,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, GetCapture, GetKeyState, ReleaseCapture, SetCapture, VIRTUAL_KEY, VK_A,
    VK_CONTROL, VK_D, VK_DOWN, VK_ESCAPE, VK_L, VK_LEFT, VK_RIGHT, VK_S, VK_SHIFT, VK_UP, VK_W,
    VK_Z,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GWLP_USERDATA, GetClientRect,
    GetCursorPos, GetForegroundWindow, GetMessageW, GetWindowLongPtrW, GetWindowRect, HWND_TOPMOST,
    IsWindowVisible, MSG, PostMessageW, RegisterClassW, SW_HIDE, SWP_NOMOVE, SWP_NOSIZE,
    SWP_SHOWWINDOW, SetCursor, SetForegroundWindow, SetTimer, SetWindowLongPtrW, SetWindowPos,
    ShowWindow, UnregisterClassW, WM_APP, WM_CANCELMODE, WM_CAPTURECHANGED, WM_CLOSE,
    WM_DEVICECHANGE, WM_DISPLAYCHANGE, WM_DPICHANGED, WM_KEYDOWN, WM_KEYUP, WM_KILLFOCUS,
    WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE, WM_MOVE, WM_POWERBROADCAST, WM_SETCURSOR, WM_SIZE,
    WM_TIMER, WNDCLASSW, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
};
use windows::core::{Error, PCWSTR, w};

use super::super::selector::{Event, Key, Selector};
use super::super::{Meta, Region, Result, hud};
use super::{Gpu, Monitor, display::PathWatch, win};

const CLASS: PCWSTR = w!("MarkshotAreaSelector");
const ACTIVE: isize = 1;
const DRAGGING: isize = 2;

// Sent messages can interrupt GetMessage or a DXGI call. Never lend a Rust
// reference to the reentrant window procedure; only the pump mutates Selector.
unsafe extern "system" fn procedure(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if message == WM_SETCURSOR {
        unsafe { SetCursor(None) };
        return LRESULT(1);
    }
    let state = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) };
    if state != 0
        && (matches!(
            message,
            WM_MOVE
                | WM_SIZE
                | WM_DISPLAYCHANGE
                | WM_DPICHANGED
                | WM_DEVICECHANGE
                | WM_POWERBROADCAST
                | WM_KILLFOCUS
                | WM_CANCELMODE
                | WM_CLOSE
        ) || (message == WM_CAPTURECHANGED && state == DRAGGING))
    {
        unsafe {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
            let _ = ShowWindow(hwnd, SW_HIDE);
            let _ = PostMessageW(Some(hwnd), WM_APP, WPARAM(0), LPARAM(0));
        }
        return LRESULT(0);
    }
    unsafe { DefWindowProcW(hwnd, message, wparam, lparam) }
}

struct Window {
    hwnd: HWND,
    instance: HINSTANCE,
}

// Hide immediately, then revoke notifications before destroying the HWND.
// Rust drops fields in declaration order.
struct Preview {
    watch: PathWatch,
    window: Window,
}

impl Drop for Preview {
    fn drop(&mut self) {
        unsafe {
            SetWindowLongPtrW(self.window.hwnd, GWLP_USERDATA, 0);
            let _ = ShowWindow(self.window.hwnd, SW_HIDE);
        }
    }
}

impl Drop for Window {
    fn drop(&mut self) {
        unsafe {
            let _ = DestroyWindow(self.hwnd);
            let _ = UnregisterClassW(CLASS, Some(self.instance));
        }
    }
}

impl Window {
    fn create(bounds: RECT) -> Result<Self> {
        let instance: HINSTANCE = win(unsafe { GetModuleHandleW(None) })?.into();
        let class = WNDCLASSW {
            lpfnWndProc: Some(procedure),
            hInstance: instance,
            lpszClassName: CLASS,
            ..Default::default()
        };
        if unsafe { RegisterClassW(&raw const class) } == 0 {
            return Err(format!(
                "cannot register capture window: {}",
                Error::from_thread()
            ));
        }
        let result = unsafe {
            CreateWindowExW(
                WS_EX_TOPMOST | WS_EX_TOOLWINDOW,
                CLASS,
                w!("Select area"),
                WS_POPUP,
                bounds.left,
                bounds.top,
                bounds.right - bounds.left,
                bounds.bottom - bounds.top,
                None,
                None,
                Some(instance),
                None,
            )
        };
        if result.is_err() {
            let _ = unsafe { UnregisterClassW(CLASS, Some(instance)) };
        }
        Ok(Self {
            hwnd: win(result)?,
            instance,
        })
    }

    fn verify(&self, monitor: &Monitor) -> Result<()> {
        monitor.current()?;
        let mut outer = RECT::default();
        let mut client = RECT::default();
        let hwnd = self.hwnd;
        win(unsafe { GetWindowRect(hwnd, &raw mut outer) })?;
        win(unsafe { GetClientRect(hwnd, &raw mut client) })?;
        let aware = unsafe {
            AreDpiAwarenessContextsEqual(
                GetWindowDpiAwarenessContext(hwnd),
                DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
            )
        };
        if !aware.as_bool()
            || unsafe { GetDpiForWindow(hwnd) } != monitor.dpi
            || unsafe { MonitorFromWindow(hwnd, MONITOR_DEFAULTTONULL) } != monitor.handle()
            || outer != monitor.bounds()
            || client.left != 0
            || client.top != 0
            || client.right != outer.right - outer.left
            || client.bottom != outer.bottom - outer.top
        {
            return Err("cannot verify capture window placement".into());
        }
        Ok(())
    }

    fn show(&self, monitor: &Monitor) -> Result<()> {
        self.verify(monitor)?;
        win(unsafe {
            SetWindowPos(
                self.hwnd,
                Some(HWND_TOPMOST),
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_SHOWWINDOW,
            )
        })?;
        unsafe {
            let _ = SetForegroundWindow(self.hwnd);
            SetWindowLongPtrW(self.hwnd, GWLP_USERDATA, ACTIVE);
            if SetTimer(Some(self.hwnd), 1, 100, None) == 0 {
                return Err("cannot monitor Windows display changes".into());
            }
        }
        self.live(monitor)
    }

    fn live(&self, monitor: &Monitor) -> Result<()> {
        self.verify(monitor)?;
        if unsafe { GetWindowLongPtrW(self.hwnd, GWLP_USERDATA) } == 0
            || !unsafe { IsWindowVisible(self.hwnd) }.as_bool()
            || unsafe { GetForegroundWindow() } != self.hwnd
        {
            return Err("capture window lost focus or display mapping".into());
        }
        Ok(())
    }

    fn swap_chain(&self, monitor: &Monitor, gpu: &Gpu, size: [u32; 2]) -> Result<IDXGISwapChain1> {
        let desc = DXGI_SWAP_CHAIN_DESC1 {
            Width: size[0],
            Height: size[1],
            Format: DXGI_FORMAT_R8G8B8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
            BufferCount: 2,
            Scaling: DXGI_SCALING_NONE,
            SwapEffect: DXGI_SWAP_EFFECT_FLIP_DISCARD,
            AlphaMode: DXGI_ALPHA_MODE_IGNORE,
            ..Default::default()
        };
        let chain = win(unsafe {
            monitor.factory.CreateSwapChainForHwnd(
                &gpu.device,
                self.hwnd,
                &raw const desc,
                None,
                &monitor.output,
            )
        })?;
        win(unsafe {
            monitor
                .factory
                .MakeWindowAssociation(self.hwnd, DXGI_MWA_NO_ALT_ENTER)
        })?;
        let restriction = win(unsafe { chain.GetRestrictToOutput() })?;
        if win(unsafe { restriction.GetDesc() })?.Monitor != monitor.handle() {
            return Err("cannot restrict capture preview to the selected display".into());
        }
        Ok(chain)
    }
}

pub(super) fn select(
    monitor: &Monitor,
    gpu: &Gpu,
    meta: &Meta,
    image: &SourceImage,
) -> Result<Region> {
    let bounds = monitor.bounds();
    let window = Window::create(bounds)?;
    let chain = window.swap_chain(monitor, gpu, meta.size)?;
    let buffer: ID3D11Texture2D = win(unsafe { chain.GetBuffer(0) })?;
    let [width, height] = meta.size;
    let mut canvas = Pixmap::new(width, height).ok_or("invalid capture preview size")?;
    let mut selector = Selector::new(meta);
    let preview = Preview {
        watch: PathWatch::start(window.hwnd)?,
        window,
    };
    preview.window.show(monitor)?;
    selector.input(Event::View {
        offset: [0.0, 0.0],
        units_per_pixel: [
            f64::from(canvas.width()) / f64::from(image.width),
            f64::from(canvas.height()) / f64::from(image.height),
        ],
    })?;
    let mut point = POINT::default();
    if unsafe { GetCursorPos(&raw mut point) }.is_ok()
        && (bounds.left..bounds.right).contains(&point.x)
        && (bounds.top..bounds.bottom).contains(&point.y)
    {
        selector.input(pointer(
            [point.x - bounds.left, point.y - bounds.top],
            meta.size,
        )?)?;
    }
    // Initialize after positioning the cursor so held zoom pivots at that point.
    sync_held(
        &mut selector,
        HELD.map(|code| unsafe { GetAsyncKeyState(i32::from(code.0)) }),
    )?;
    let mut first_frame = true;
    loop {
        hud::draw(&mut canvas.as_mut(), image, &selector)?;
        // UpdateSubresource consumes the reused RGBA drawing buffer synchronously.
        // RESTRICT_TO_OUTPUT must accompany every Present1, not just creation.
        unsafe {
            gpu.context.UpdateSubresource(
                &buffer,
                0,
                None,
                canvas.data().as_ptr().cast(),
                width * 4,
                0,
            );
        }
        preview.window.live(monitor)?;
        if first_frame {
            // Close the gap between initial enumeration and arming the watch.
            monitor.verify_path()?;
            first_frame = false;
        }
        preview.watch.check()?;
        unsafe {
            let params = DXGI_PRESENT_PARAMETERS::default();
            let status = chain.Present1(1, DXGI_PRESENT_RESTRICT_TO_OUTPUT, &raw const params);
            win(status.ok())?;
            if status != S_OK {
                return Err("Windows capture preview is no longer visible".into());
            }
        }
        if let Some(region) = next_input(&preview, monitor, gpu, &mut selector)? {
            preview.window.live(monitor)?;
            preview.watch.check()?;
            return Ok(region);
        }
    }
}

fn next_input(
    preview: &Preview,
    monitor: &Monitor,
    gpu: &Gpu,
    selector: &mut Selector,
) -> Result<Option<Region>> {
    let window = &preview.window;
    let hwnd = window.hwnd;
    loop {
        let mut msg = MSG::default();
        if unsafe { GetMessageW(&raw mut msg, None, 0, 0) }.0 <= 0 {
            return Err("Windows capture selection interrupted".into());
        }
        preview.watch.check()?;
        if msg.hwnd != hwnd {
            unsafe { DispatchMessageW(&raw const msg) };
            continue;
        }
        if unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } == 0 {
            return selector.input(Event::MappingLost);
        }
        match msg.message {
            WM_MOUSEMOVE | WM_LBUTTONDOWN | WM_LBUTTONUP => {
                selector.input(pointer(position(msg.lParam), selector.size)?)?;
                if msg.message == WM_LBUTTONDOWN {
                    unsafe {
                        SetCapture(hwnd);
                        if GetCapture() != hwnd {
                            return selector.input(Event::MappingLost);
                        }
                        SetWindowLongPtrW(hwnd, GWLP_USERDATA, DRAGGING);
                    }
                    return selector.input(Event::Down);
                }
                if msg.message == WM_LBUTTONUP && unsafe { GetCapture() } == hwnd {
                    unsafe { SetWindowLongPtrW(hwnd, GWLP_USERDATA, ACTIVE) };
                    win(unsafe { ReleaseCapture() })?;
                    return selector.input(Event::Up);
                }
                return Ok(None);
            }
            WM_KEYDOWN | WM_KEYUP => {
                if HELD.iter().any(|code| usize::from(code.0) == msg.wParam.0) {
                    // Queue-relative state accounts for both Shift/Ctrl keys
                    // and keeps releases ordered with pointer samples.
                    sync_held(
                        selector,
                        HELD.map(|code| unsafe { GetKeyState(i32::from(code.0)) }),
                    )?;
                    return Ok(None);
                }
                let pressed = msg.message == WM_KEYDOWN;
                // Bit 30 distinguishes a repeated key-down from a new press.
                if pressed && msg.lParam.0 & (1 << 30) != 0 {
                    continue;
                }
                if let Some(key) = key(msg.wParam) {
                    return selector.input(Event::Key { key, pressed });
                }
            }
            WM_TIMER => {
                window.live(monitor)?;
                monitor.verify_path()?;
                win(unsafe { gpu.device.GetDeviceRemovedReason() })?;
            }
            _ => {
                unsafe { DispatchMessageW(&raw const msg) };
            }
        }
    }
}

fn position(value: LPARAM) -> [i32; 2] {
    let [x0, x1, y0, y1, ..] = value.0.to_le_bytes();
    [
        i32::from(i16::from_le_bytes([x0, x1])),
        i32::from(i16::from_le_bytes([y0, y1])),
    ]
}

fn pointer(point: [i32; 2], size: [u32; 2]) -> Result<Event> {
    let mut boundary = [0.0; 2];
    for i in 0..2 {
        let sample = u32::try_from(point[i])
            .ok()
            .filter(|&v| v < size[i])
            .ok_or("pointer is outside the captured display")?;
        // Integer client coordinates stop one unit short of the far boundary.
        boundary[i] = f64::from(if sample > 0 && sample + 1 == size[i] {
            size[i]
        } else {
            sample
        });
    }
    Ok(Event::Pointer(boundary))
}

const HELD: [VIRTUAL_KEY; 3] = [VK_SHIFT, VK_CONTROL, VK_Z];

fn sync_held(selector: &mut Selector, states: [i16; 3]) -> Result<()> {
    for (key, state) in [Key::Shift, Key::Slow, Key::Zoom].into_iter().zip(states) {
        selector.input(Event::Key {
            key,
            pressed: state < 0,
        })?;
    }
    Ok(())
}

fn key(value: WPARAM) -> Option<Key> {
    Some(match VIRTUAL_KEY(u16::try_from(value.0).ok()?) {
        VK_LEFT | VK_A => Key::Left,
        VK_RIGHT | VK_D => Key::Right,
        VK_UP | VK_W => Key::Up,
        VK_DOWN | VK_S => Key::Down,
        VK_L => Key::Lens,
        VK_ESCAPE => Key::Escape,
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::{Event, LPARAM, Meta, Result, Selector, pointer, position, sync_held};
    use crate::capture::Rotation;

    #[test]
    fn held_before_activation_applies_to_the_first_drag() -> Result<()> {
        let meta = Meta {
            size: [100, 100],
            rotation: Rotation::R0,
            stable_id: None,
            number: None,
            scale: Some(1.0),
        };
        let down = i16::MIN;
        for (states, size) in [
            ([down, 0, 0], [40, 40]),
            ([0, down, 0], [20, 10]),
            ([0, 0, down], [8, 4]),
            ([down, down, down], [1, 1]),
            ([1, 1, 1], [80, 40]),
        ] {
            let mut selector = Selector::new(&meta);
            selector.input(Event::View {
                offset: [0.0; 2],
                units_per_pixel: [1.0; 2],
            })?;
            selector.input(Event::Pointer([10.0, 10.0]))?;
            sync_held(&mut selector, states)?;
            selector.input(Event::Down)?;
            selector.input(Event::Pointer([90.0, 50.0]))?;
            assert_eq!(selector.input(Event::Up)?, Some([10, 10, size[0], size[1]]));
        }
        Ok(())
    }

    #[test]
    fn full_display_drags_include_the_terminal_pixels_in_both_directions() -> Result<()> {
        let meta = Meta {
            size: [1920, 1080],
            rotation: Rotation::R0,
            stable_id: None,
            number: None,
            scale: Some(1.0),
        };
        let origin = LPARAM(0);
        let (x, y) = (1919_isize, 1079_isize);
        let corner = LPARAM((y << 16) | x);
        for (start, end) in [(origin, corner), (corner, origin)] {
            let mut selector = Selector::new(&meta);
            selector.input(Event::View {
                offset: [0.0; 2],
                units_per_pixel: [1.0; 2],
            })?;
            selector.input(pointer(position(start), meta.size)?)?;
            selector.input(Event::Down)?;
            selector.input(pointer(position(end), meta.size)?)?;
            assert_eq!(selector.input(Event::Up)?, Some([0, 0, 1920, 1080]));
        }
        Ok(())
    }

    #[test]
    fn captured_drag_preserves_negative_client_coordinates() {
        assert_eq!(position(LPARAM(0x0010_fffe)), [-2, 16]);
        assert_eq!(position(LPARAM(-65534)), [2, -1]);
        for point in [[-2, 16], [2, -1], [100, 0], [0, 100]] {
            assert!(pointer(point, [100, 100]).is_err());
        }
    }
}
