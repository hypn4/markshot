//! A single cursor-free Windows Graphics Capture frame, read back through D3D11.

mod display;
mod overlay;

use std::sync::mpsc;
use std::time::Duration;

use markshot::image_io::{ColorSpace, SourceImage};
use windows::Foundation::TypedEventHandler;
use windows::Graphics::Capture::{
    Direct3D11CaptureFrame, Direct3D11CaptureFramePool, GraphicsCaptureItem, GraphicsCaptureSession,
};
use windows::Graphics::DirectX::{Direct3D11::IDirect3DDevice, DirectXPixelFormat};
use windows::Graphics::SizeInt32;
use windows::Security::Authorization::AppCapabilityAccess::{
    AppCapability, AppCapabilityAccessStatus as Access,
};
use windows::System::Profile::AnalyticsInfo;
use windows::Win32::Foundation::{E_ACCESSDENIED, HMODULE};
use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_UNKNOWN;
use windows::Win32::Graphics::Direct3D11::{
    D3D11_BOX, D3D11_CPU_ACCESS_READ, D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_MAP_READ,
    D3D11_MAPPED_SUBRESOURCE, D3D11_SDK_VERSION, D3D11_TEXTURE2D_DESC, D3D11_USAGE_STAGING,
    D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext, ID3D11Multithread, ID3D11Texture2D,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Dxgi::{DXGI_ERROR_ACCESS_DENIED, IDXGIAdapter, IDXGIDevice};
use windows::Win32::System::WinRT::Direct3D11::{
    CreateDirect3D11DeviceFromDXGIDevice, IDirect3DDxgiInterfaceAccess,
};
use windows::Win32::System::WinRT::Graphics::Capture::IGraphicsCaptureItemInterop;
use windows::Win32::System::WinRT::{RO_INIT_MULTITHREADED, RoInitialize, RoUninitialize};
use windows::Win32::UI::HiDpi::{
    DPI_AWARENESS_CONTEXT, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetThreadDpiAwarenessContext,
};
use windows::core::{HSTRING, IInspectable, Interface, factory};

use self::display::Monitor;
use super::{Mode, Record, Region, Request, Result, Shot, frame, target};

fn win<T>(result: windows::core::Result<T>) -> Result<T> {
    result.map_err(|error| match error.code() {
        E_ACCESSDENIED | DXGI_ERROR_ACCESS_DENIED => {
            format!("Windows denied screen capture permission: {error}")
        }
        _ => format!("Windows capture failed: {error}"),
    })
}

struct Apartment(DPI_AWARENESS_CONTEXT);

impl Drop for Apartment {
    fn drop(&mut self) {
        // The previous context may be DPI_AWARENESS_CONTEXT_UNAWARE (-1).
        unsafe {
            SetThreadDpiAwarenessContext(self.0);
            RoUninitialize();
        }
    }
}

pub(super) fn acquire(req: &Request, saved: Option<&Record>) -> Result<Shot> {
    win(unsafe { RoInitialize(RO_INIT_MULTITHREADED) })?;
    let previous =
        unsafe { SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
    if previous.0.is_null() {
        unsafe { RoUninitialize() };
        return Err("cannot enable per-monitor DPI awareness".into());
    }
    let _apartment = Apartment(previous);
    let version = win(win(AnalyticsInfo::VersionInfo())?.DeviceFamilyVersion())?
        .to_string_lossy()
        .parse::<u64>()
        .map_err(|_| "cannot determine the Windows build")?;
    // DeviceFamilyVersion packs major, minor, build, revision in four 16-bit fields.
    let build = (version >> 16) & 0xffff;
    if build < 19041 || !win(GraphicsCaptureSession::IsSupported())? {
        return Err("screen capture requires Windows 10 build 19041+ with WGC support".into());
    }
    permission(&req.mode, build, || {
        let name = HSTRING::from("graphicsCaptureProgrammatic");
        win(AppCapability::Create(&name).and_then(|cap| cap.CheckAccess()))
    })?;

    let use_pointer = matches!(req.mode, Mode::Drag) && req.display.is_none();
    let (displays, monitors) = display::enumerate(use_pointer)?;
    let target = target::resolve(req, &displays, saved)?;
    let monitor = &monitors[target.index];
    let [width, height] = target.meta.size;
    let extent = target.region.unwrap_or([0, 0, width, height]);
    frame::rgba_len([extent[2], extent[3]])?;
    monitor.verify()?;
    let gpu = Gpu::new(&monitor.adapter)?;
    let image = gpu.capture(monitor, target.meta.size, extent)?;
    let region = if let Some(region) = target.region {
        region
    } else {
        monitor.verify()?;
        overlay::select(monitor, &gpu, &target.meta, &image)?
    };
    monitor.verify()?;
    frame::finish(target.meta, image, region, extent)
}

// CheckAccess only reads the caller's current status. Programmatic capture is a
// 20348+ capability. Unpackaged Win32 interop alone is not evidence of approval.
// https://learn.microsoft.com/uwp/api/windows.security.authorization.appcapabilityaccess.appcapabilityaccessstatus
fn permission(mode: &Mode, build: u64, check: impl FnOnce() -> Result<Access>) -> Result<()> {
    if matches!(mode, Mode::Drag) {
        return Ok(());
    }
    if build < 20348 {
        return Err("cannot confirm unattended capture permission on this Windows build".into());
    }
    match check() {
        Ok(Access::Allowed) => Ok(()),
        Ok(Access::DeniedByUser | Access::DeniedBySystem) => {
            Err("Windows denied unattended capture permission".into())
        }
        Ok(_) => Err("Windows has not confirmed programmatic capture permission".into()),
        Err(reason) => Err(format!(
            "cannot confirm Windows capture permission: {reason}"
        )),
    }
}

struct Gpu {
    device: ID3D11Device,
    context: ID3D11DeviceContext,
}

impl Gpu {
    fn new(adapter: &IDXGIAdapter) -> Result<Self> {
        let mut device = None;
        let mut context = None;
        win(unsafe {
            D3D11CreateDevice(
                adapter,
                D3D_DRIVER_TYPE_UNKNOWN,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                None,
                D3D11_SDK_VERSION,
                Some(&raw mut device),
                None,
                Some(&raw mut context),
            )
        })?;
        let device = device.ok_or("missing D3D11 device")?;
        let context = context.ok_or("missing D3D11 context")?;
        let lock: ID3D11Multithread = win(context.cast())?;
        let _ = unsafe { lock.SetMultithreadProtected(true) };
        Ok(Self { device, context })
    }

    fn capture(&self, monitor: &Monitor, size: [u32; 2], extent: Region) -> Result<SourceImage> {
        let interop = win(factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>())?;
        let item: GraphicsCaptureItem = win(unsafe { interop.CreateForMonitor(monitor.handle()) })?;
        let dimensions = win(item.Size())?;
        if pixels(dimensions)? != size {
            return Err("Windows capture item changed size".into());
        }
        let dxgi: IDXGIDevice = win(self.device.cast())?;
        let device: IDirect3DDevice =
            win(unsafe { CreateDirect3D11DeviceFromDXGIDevice(&dxgi) }
                .and_then(|device| device.cast()))?;
        let pool = win(Direct3D11CaptureFramePool::CreateFreeThreaded(
            &device,
            DirectXPixelFormat::B8G8R8A8UIntNormalized,
            1,
            dimensions,
        ))?;
        let session = win(pool.CreateCaptureSession(&item))?;
        let result = self.one_frame(&pool, &session, size, extent);
        let stop = win(session.Close());
        let close = win(pool.Close());
        let image = result?;
        stop?;
        close?;
        Ok(image)
    }

    fn one_frame(
        &self,
        pool: &Direct3D11CaptureFramePool,
        session: &GraphicsCaptureSession,
        size: [u32; 2],
        extent: Region,
    ) -> Result<SourceImage> {
        win(session.SetIsCursorCaptureEnabled(false))?;
        if win(session.IsCursorCaptureEnabled())? {
            return Err("Windows cannot disable the captured cursor".into());
        }
        let (sender, receiver) = mpsc::sync_channel(1);
        let handler =
            TypedEventHandler::<Direct3D11CaptureFramePool, IInspectable>::new(move |_, _| {
                let _ = sender.try_send(());
                Ok(())
            });
        let token = win(pool.FrameArrived(&handler))?;
        win(session.StartCapture())?;
        let arrival = receiver.recv_timeout(Duration::from_secs(5));
        win(pool.RemoveFrameArrived(token))?;
        arrival.map_err(|_| "Windows did not deliver a capture frame in time")?;
        let frame = win(pool.TryGetNextFrame())?;
        let image = self.readback(&frame, size, extent);
        win(frame.Close())?;
        image
    }

    fn readback(
        &self,
        frame: &Direct3D11CaptureFrame,
        size: [u32; 2],
        extent: Region,
    ) -> Result<SourceImage> {
        let access: IDirect3DDxgiInterfaceAccess = win(win(frame.Surface())?.cast())?;
        let texture: ID3D11Texture2D = win(unsafe { access.GetInterface() })?;
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        unsafe { texture.GetDesc(&raw mut desc) };
        let visible = visible_size(win(frame.ContentSize())?, &desc)?;
        if visible != size {
            return Err("Windows display changed during capture".into());
        }
        let area = readback_box(extent, visible)?;
        let [_, _, width, height] = extent;
        let staging = D3D11_TEXTURE2D_DESC {
            Width: width,
            Height: height,
            MipLevels: 1,
            ArraySize: 1,
            Format: desc.Format,
            SampleDesc: desc.SampleDesc,
            Usage: D3D11_USAGE_STAGING,
            CPUAccessFlags: D3D11_CPU_ACCESS_READ.0.cast_unsigned(),
            ..Default::default()
        };
        let mut copy = None;
        win(unsafe {
            self.device
                .CreateTexture2D(&raw const staging, None, Some(&raw mut copy))
        })?;
        let copy = copy.ok_or("missing D3D11 staging texture")?;
        // The checked-out frame owns the source until the blocking Map completes.
        let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
        unsafe {
            self.context.CopySubresourceRegion(
                &copy,
                0,
                0,
                0,
                0,
                &texture,
                0,
                Some(&raw const area),
            );
            win(self
                .context
                .Map(&copy, 0, D3D11_MAP_READ, 0, Some(&raw mut mapped)))?;
        }
        // SAFETY: only the mapped texture's initialized texels are read, before Unmap.
        let rgba = unsafe { copy_rows(mapped.pData.cast(), mapped.RowPitch, [width, height]) };
        unsafe { self.context.Unmap(&copy, 0) };
        win(unsafe { self.device.GetDeviceRemovedReason() })?;
        Ok(SourceImage {
            width,
            height,
            rgba: rgba?,
            dpi: None,
            icc: None,
            color_space: ColorSpace::Srgb,
        })
    }
}

fn pixels(size: SizeInt32) -> Result<[u32; 2]> {
    match (u32::try_from(size.Width), u32::try_from(size.Height)) {
        (Ok(w @ 1..), Ok(h @ 1..)) => Ok([w, h]),
        _ => Err("invalid Windows frame dimensions".into()),
    }
}

fn visible_size(content: SizeInt32, texture: &D3D11_TEXTURE2D_DESC) -> Result<[u32; 2]> {
    let [width, height] = pixels(content)?;
    if width > texture.Width || height > texture.Height {
        return Err("Windows capture content was clipped by its texture".into());
    }
    if texture.Format != DXGI_FORMAT_B8G8R8A8_UNORM || texture.SampleDesc.Count != 1 {
        return Err("unsupported Windows capture pixel format".into());
    }
    Ok([width, height])
}

fn readback_box(r: Region, visible: [u32; 2]) -> Result<D3D11_BOX> {
    frame::validate(r, visible)?;
    let [left, top, width, height] = r;
    Ok(D3D11_BOX {
        left,
        top,
        front: 0,
        right: left + width,
        bottom: top + height,
        back: 1,
    })
}

/// Copies the visible BGRA texels, skipping all padding.
///
/// # Safety
/// `data` must point to `size[1]` readable rows of `size[0]` BGRA texels at `pitch` byte intervals.
unsafe fn copy_rows(data: *const u8, pitch: u32, size: [u32; 2]) -> Result<Vec<u8>> {
    let len = frame::rgba_len(size)?;
    let row_len = size[0] as usize * 4;
    if data.is_null() || (pitch as usize) < row_len {
        return Err("invalid Windows capture row pitch".into());
    }
    let mut rgba = Vec::with_capacity(len);
    for y in 0..size[1] as usize {
        let row = unsafe { std::slice::from_raw_parts(data.add(y * pitch as usize), row_len) };
        for &[b, g, r, a] in row.as_chunks::<4>().0 {
            rgba.extend_from_slice(&[r, g, b, a]);
        }
    }
    Ok(rgba)
}

#[cfg(test)]
mod tests {
    use windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC;

    use super::*;

    #[test]
    fn visible_edge() -> Result<()> {
        let texture = D3D11_TEXTURE2D_DESC {
            Width: 2048,
            Height: 1080,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            ..Default::default()
        };
        let visible = visible_size(
            SizeInt32 {
                Width: 1920,
                Height: 1080,
            },
            &texture,
        )?;
        assert!(readback_box([1919, 0, 2, 1], [1920, 1080]).is_err());
        assert_eq!(readback_box([1919, 0, 1, 1], [1920, 1080])?.right, 1920);
        assert!(readback_box([1920, 0, 1, 1], visible).is_err());
        assert!(
            visible_size(
                SizeInt32 {
                    Width: 2049,
                    Height: 1080
                },
                &texture
            )
            .is_err()
        );
        Ok(())
    }

    #[test]
    fn row_pitch_is_not_image_width() -> Result<()> {
        let rows = [3_u8, 2, 1, 255, 0, 0, 0, 0, 7, 6, 5, 255];
        // SAFETY: two four-byte rows, starting eight bytes apart.
        let pixels = unsafe { copy_rows(rows.as_ptr(), 8, [1, 2]) }?;
        assert_eq!(pixels, [1, 2, 3, 255, 5, 6, 7, 255]);
        Ok(())
    }

    #[test]
    fn capability_alone_cannot_authorize_automation() -> Result<()> {
        for mode in [Mode::Region([0, 0, 1, 1]), Mode::Repeat] {
            assert!(permission(&mode, 19041, || Ok(Access::Allowed)).is_err());
            for status in [
                Access::NotDeclaredByApp,
                Access::DeniedBySystem,
                Access::DeniedByUser,
                Access::UserPromptRequired,
                Access(-1),
            ] {
                assert!(permission(&mode, 20348, || Ok(status)).is_err());
            }
            assert!(permission(&mode, 20348, || Err("unknown".into())).is_err());
            permission(&mode, 20348, || Ok(Access::Allowed))?;
        }
        permission(&Mode::Drag, 19041, || panic!("unexpected access query"))
    }

    #[test]
    fn known_region_copies_only_requested_texels() -> Result<()> {
        let area = readback_box([3, 5, 10, 7], [20, 20])?;
        assert_eq!(
            [area.left, area.top, area.right, area.bottom],
            [3, 5, 13, 12]
        );
        assert_eq!([area.front, area.back], [0, 1]);
        assert!(readback_box([u32::MAX, 0, 2, 1], [20, 20]).is_err());
        Ok(())
    }
}
