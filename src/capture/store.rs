//! Publish a complete crop first, commit replay geometry second, report last.

use std::env;
use std::fs::{self, File};
use std::io::{self, BufReader, Write};
use std::path::{Path, PathBuf};

use markshot::image_io::encode_png;
use serde::Serialize;
use tempfile::{NamedTempFile, TempPath};

use super::{Record, Region, Result, Shot};

pub(super) fn state_path() -> Result<PathBuf> {
    #[cfg(target_os = "macos")]
    let root = env::home_dir().map(|home| home.join("Library/Application Support"));
    #[cfg(windows)]
    let root = env::var_os("LOCALAPPDATA").map(PathBuf::from);
    #[cfg(not(any(target_os = "macos", windows)))]
    let root = env::var_os("XDG_STATE_HOME")
        .map(PathBuf::from)
        .filter(|dir| dir.is_absolute())
        .or_else(|| env::home_dir().map(|home| home.join(".local/state")));

    root.filter(|dir| dir.is_absolute())
        .map(|dir| dir.join("markshot/capture.json"))
        .ok_or_else(|| "cannot locate the per-user capture state directory".into())
}

struct Destinations {
    out: PathBuf,
    state: PathBuf,
    state_existed: bool,
}

pub(super) struct Store {
    paths: Destinations,
    png: Stage,
    repeat: Stage,
}

struct Pending {
    paths: Destinations,
    png: Stage,
    repeat: Stage,
    report: Report,
}

#[derive(Serialize)]
struct Report {
    width: u32,
    height: u32,
    region: Region,
    display: Option<u32>,
    scale: Option<f64>,
}

impl Store {
    pub(super) fn prepare(out: &Path, state: &Path) -> Result<Self> {
        let out = destination(out, None).map_err(|e| format!("output {}: {e}", out.display()))?;
        if metadata(&out)?.is_some() {
            return Err(format!("output {} already exists", out.display()));
        }
        let state = destination(state, Some(&out))
            .map_err(|e| format!("repeat state {}: {e}", state.display()))?;
        // Retaining an open destination can block atomic replacement on Windows.
        let state_existed = open_state(&state)?.is_some();
        let png = Stage::new(&out).map_err(|e| format!("stage PNG for {}: {e}", out.display()))?;
        let repeat = Stage::new(&state)
            .map_err(|e| format!("stage repeat state for {}: {e}", state.display()))?;
        Ok(Self {
            paths: Destinations {
                out,
                state,
                state_existed,
            },
            png,
            repeat,
        })
    }

    pub(super) fn load(&self) -> Result<Record> {
        let file = open_state(&self.paths.state)?.ok_or("no saved capture to repeat")?;
        let saved: Option<Record> = serde_json::from_reader(BufReader::new(file))
            .map_err(|e| format!("invalid repeat state: {e}"))?;
        let record = saved.ok_or("last capture cannot be verified for repeat")?;
        record.validate()?;
        Ok(record)
    }

    pub(super) fn publish(self, shot: Shot, stdout: &mut dyn Write) -> Result<()> {
        self.publish_png(shot)?.commit(stdout)
    }

    fn publish_png(mut self, shot: Shot) -> Result<Pending> {
        let report = Report {
            width: shot.image.width,
            height: shot.image.height,
            region: shot.region,
            display: shot.meta.number,
            scale: shot.meta.scale,
        };
        let record = Record::from_shot(&shot);
        let encoded = encode_png(
            report.width,
            report.height,
            &shot.image.rgba,
            report.scale.map(|scale| 72.0 * scale),
            shot.image.icc.as_deref(),
        )
        .map_err(|e| format!("encode PNG: {e}"))?;
        drop(shot);
        self.png
            .write(&encoded)
            .map_err(|e| format!("stage PNG: {e}"))?;
        drop(encoded);
        let json = serde_json::to_vec(&record).map_err(|e| format!("encode repeat state: {e}"))?;
        self.repeat
            .write(&json)
            .map_err(|e| format!("stage repeat state: {e}"))?;
        self.png
            .publish(&self.paths.out, false)
            .map_err(|e| format!("publish PNG {}: {e}", self.paths.out.display()))?;
        Ok(Pending {
            paths: self.paths,
            png: self.png,
            repeat: self.repeat,
            report,
        })
    }
}

// Neither the stage nor its directory may automatically unlink by name:
// a replacement or a quarantined file may need to survive cancellation.
struct PrivateDir {
    path: TempPath,
    retained_file: bool,
}

fn report_cleanup(stderr: &mut dyn Write, path: &Path, error: &io::Error) {
    if error.kind() != io::ErrorKind::NotFound {
        let _ = writeln!(
            stderr,
            "error: capture: cleanup failed: {error}; retained at {}",
            path.display()
        );
    }
}

impl Drop for PrivateDir {
    fn drop(&mut self) {
        // A retained stage was already reported at its exact path.
        if !self.retained_file
            && let Err(e) = fs::remove_dir(&self.path)
        {
            report_cleanup(&mut io::stderr().lock(), &self.path, &e);
        }
    }
}

struct Stage {
    file: File,
    name: Option<TempPath>,
    // Drop file and directory handles before trying to remove the directory.
    #[cfg(windows)]
    _pin: File,
    dir: PrivateDir,
}

impl Stage {
    fn new(target: &Path) -> io::Result<Self> {
        let dir = PrivateDir {
            path: tempfile::Builder::new()
                .prefix(".markshot-")
                .rand_bytes(16)
                .disable_cleanup(true)
                .make_in(parent(target), create_private_dir)?
                .into_temp_path(),
            retained_file: false,
        };
        #[cfg(windows)]
        let pin = pin_private_dir(&dir.path)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let info = fs::symlink_metadata(&dir.path)?;
            if !info.is_dir() || info.permissions().mode() & 0o077 != 0 {
                return Err(io::Error::other(
                    "cannot establish a private staging directory",
                ));
            }
        }
        let (file, mut name) = NamedTempFile::new_in(&dir.path)?.into_parts();
        name.disable_cleanup(true);
        Ok(Self {
            file,
            name: Some(name),
            #[cfg(windows)]
            _pin: pin,
            dir,
        })
    }

    fn path(&self) -> &Path {
        self.name.as_deref().expect("stage has not been published")
    }

    fn write(&mut self, data: &[u8]) -> io::Result<()> {
        verify(self.path(), &self.file)?;
        self.file.write_all(data)?;
        self.file.flush()?;
        self.file.sync_all()
    }

    fn publish(&mut self, target: &Path, replace: bool) -> io::Result<()> {
        verify(self.path(), &self.file)?;
        let name = self.name.take().expect("stage is published only once");
        let result = if replace {
            name.persist(target)
        } else {
            name.persist_noclobber(target)
        };
        result.map_err(|failure| {
            self.name = Some(failure.path);
            failure.error
        })
    }
}

impl Drop for Stage {
    fn drop(&mut self) {
        if let Some(name) = &self.name
            && let Err(e) = verify(name, &self.file).and_then(|()| fs::remove_file(name))
        {
            self.dir.retained_file = e.kind() != io::ErrorKind::NotFound;
            report_cleanup(&mut io::stderr().lock(), name, &e);
        }
    }
}

#[cfg(unix)]
fn create_private_dir(path: &Path) -> io::Result<()> {
    use std::os::unix::fs::DirBuilderExt;
    fs::DirBuilder::new().mode(0o700).create(path)
}

#[cfg(windows)]
fn create_private_dir(path: &Path) -> io::Result<()> {
    use windows::Win32::Foundation::{HLOCAL, LocalFree};
    use windows::Win32::Security::Authorization::{
        ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
    };
    use windows::Win32::Security::{PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES};
    use windows::Win32::Storage::FileSystem::CreateDirectoryW;
    use windows::core::{HSTRING, w};

    // Protected DACL, granting only the owner full control of the directory
    // and its children. Never create with the parent's ACL then tighten it.
    let mut descriptor = PSECURITY_DESCRIPTOR::default();
    // SAFETY: the SDDL is terminated and the out pointer is writable. The
    // returned LocalAlloc buffer lives through CreateDirectoryW and is freed once.
    unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            w!("D:P(A;OICI;FA;;;OW)"),
            SDDL_REVISION_1,
            &raw mut descriptor,
            None,
        )
        .map_err(io::Error::other)?;
        let attributes = SECURITY_ATTRIBUTES {
            nLength: u32::try_from(size_of::<SECURITY_ATTRIBUTES>()).unwrap(),
            lpSecurityDescriptor: descriptor.0,
            ..Default::default()
        };
        let result = CreateDirectoryW(&HSTRING::from(path), Some(&raw const attributes));
        let _ = LocalFree(Some(HLOCAL(descriptor.0)));
        result.map_err(io::Error::other)
    }
}

#[cfg(windows)]
fn pin_private_dir(path: &Path) -> io::Result<File> {
    use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
    use std::os::windows::io::AsRawHandle;
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::Storage::FileSystem::{
        FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
        FILE_SHARE_READ, FILE_SHARE_WRITE, GetVolumeInformationByHandleW,
    };
    use windows::Win32::System::SystemServices::FILE_PERSISTENT_ACLS;

    // Deny delete sharing so even a shared parent cannot be used to rename
    // the directory out from under a checked stage.
    let dir = File::options()
        .read(true)
        .share_mode(FILE_SHARE_READ.0 | FILE_SHARE_WRITE.0)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS.0 | FILE_FLAG_OPEN_REPARSE_POINT.0)
        .open(path)?;
    let info = dir.metadata()?;
    let mut flags = 0;
    // SAFETY: dir stays open and flags is writable for the duration of the call.
    unsafe {
        GetVolumeInformationByHandleW(
            HANDLE(dir.as_raw_handle()),
            None,
            None,
            None,
            Some(&raw mut flags),
            None,
        )
    }
    .map_err(io::Error::other)?;
    if !info.is_dir()
        || info.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0
        || flags & FILE_PERSISTENT_ACLS == 0
    {
        return Err(io::Error::other(
            "cannot establish a private staging directory",
        ));
    }
    Ok(dir)
}

impl Pending {
    fn commit(self, stdout: &mut dyn Write) -> Result<()> {
        let Self {
            paths,
            png,
            mut repeat,
            report,
        } = self;
        if let Err(e) = paths.commit_state(&mut repeat) {
            let failure = format!("publish repeat state {}: {e}", paths.state.display());
            return match rollback(&paths.out, &png) {
                Ok(()) => Err(failure),
                Err(reason) => Err(format!("{failure}; PNG cleanup failed: {reason}")),
            };
        }

        serde_json::to_writer(&mut *stdout, &report)
            .map_err(io::Error::other)
            .and_then(|()| stdout.write_all(b"\n"))
            .and_then(|()| stdout.flush())
            .map_err(|e| format!("write report: {e}; PNG and repeat state remain committed"))
    }
}

impl Destinations {
    fn commit_state(&self, repeat: &mut Stage) -> Result<()> {
        // Existing state is last-writer-wins, not an identity-conditional
        // swap. For initially absent state, do not clobber a new entry.
        if self.state_existed && metadata(&self.state)?.is_some_and(|info| !info.is_file()) {
            return Err("repeat state is no longer a regular file".into());
        }
        repeat
            .publish(&self.state, self.state_existed)
            .map_err(|e| e.to_string())
    }
}

fn open_state(path: &Path) -> Result<Option<File>> {
    let Some(info) = metadata(path)? else {
        return Ok(None);
    };
    if !info.is_file() || info.permissions().readonly() {
        return Err(format!("unusable repeat state {}", path.display()));
    }
    let file = File::open(path).map_err(|e| format!("open repeat state: {e}"))?;
    verify(path, &file).map_err(|e| format!("verify repeat state: {e}"))?;
    Ok(Some(file))
}

fn metadata(path: &Path) -> Result<Option<fs::Metadata>> {
    match fs::symlink_metadata(path) {
        Ok(info) => Ok(Some(info)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("inspect {}: {e}", path.display())),
    }
}

fn parent(path: &Path) -> &Path {
    path.parent()
        .filter(|dir| !dir.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."))
}

// Resolve parent aliases, never the leaf. Only the state directory may be
// missing; check its ancestors before creating anything at the output name.
fn destination(path: &Path, avoid: Option<&Path>) -> io::Result<PathBuf> {
    let name = path
        .file_name()
        .filter(|name| {
            path.as_os_str()
                .as_encoded_bytes()
                .ends_with(name.as_encoded_bytes())
        })
        .ok_or_else(|| io::Error::other("expected a file name"))?;
    #[cfg(windows)]
    if name.as_encoded_bytes().contains(&b':') || name.to_string_lossy().ends_with(['.', ' ']) {
        return Err(io::Error::other("invalid file name"));
    }
    let mut dir = parent(path);
    let mut missing = Vec::new();
    let mut resolved = loop {
        match dir.canonicalize() {
            Ok(dir) => break dir,
            Err(e) if avoid.is_some() && e.kind() == io::ErrorKind::NotFound => {
                missing.push(dir.file_name().ok_or(e)?);
                dir = parent(dir);
            }
            Err(e) => return Err(e),
        }
    };
    for part in missing.iter().rev().copied().chain([name]) {
        resolved.push(part);
        if let Some(out) = avoid
            && (resolved == out
                || (cfg!(any(windows, target_os = "macos"))
                    && resolved.as_os_str().eq_ignore_ascii_case(out.as_os_str())))
        {
            return Err(io::Error::other("output and repeat state must be separate"));
        }
    }
    if !missing.is_empty() {
        let mut builder = fs::DirBuilder::new();
        #[cfg(unix)]
        std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
        builder.recursive(true).create(parent(&resolved))?;
    }
    Ok(resolved)
}

fn rollback(out: &Path, png: &Stage) -> Result<()> {
    verify(out, &png.file).map_err(|e| format!("unsafe to remove {}: {e}", out.display()))?;
    quarantine(out, png)
}

fn quarantine(out: &Path, png: &Stage) -> Result<()> {
    // Reuse the isolated PNG staging directory on the output filesystem.
    let held = png.dir.path.join("held");
    if metadata(&held)?.is_some() {
        return Err(format!(
            "quarantine occupied; PNG left at {}",
            out.display()
        ));
    }
    fs::rename(out, &held).map_err(|e| format!("cannot quarantine {}: {e}", out.display()))?;
    discard_or_restore(&held, out, &png.file)
}

fn discard_or_restore(held: &Path, out: &Path, expected: &File) -> Result<()> {
    if let Err(e) = verify(held, expected) {
        let reason = format!("unsafe to remove {}: {e}", out.display());
        return match restore(held, out) {
            Ok(()) => Err(format!("{reason}; replacement restored")),
            Err(e) => Err(format!(
                "{reason}; restore failed: {e}; retained at {}",
                held.display()
            )),
        };
    }
    fs::remove_file(held)
        .map_err(|e| format!("cannot remove PNG retained at {}: {e}", held.display()))
}

#[cfg(unix)]
fn restore(held: &Path, out: &Path) -> io::Result<()> {
    let mut path = TempPath::try_from_path(held)?;
    path.disable_cleanup(true);
    path.persist_noclobber(out).map_err(|e| e.error)
}

#[cfg(windows)]
fn restore(held: &Path, out: &Path) -> io::Result<()> {
    use windows::Win32::Storage::FileSystem::MoveFileW;
    use windows::core::HSTRING;

    // Unlike TempPath::persist_noclobber on Windows, this won't change the
    // attributes of a replacement. Both paths are valid for the call.
    unsafe { MoveFileW(&HSTRING::from(held), &HSTRING::from(out)) }.map_err(io::Error::other)
}

#[cfg(unix)]
fn verify(path: &Path, expected: &File) -> io::Result<()> {
    use std::os::unix::fs::MetadataExt;

    let found = fs::symlink_metadata(path)?;
    let original = expected.metadata()?;
    if found.is_file() && (found.dev(), found.ino()) == (original.dev(), original.ino()) {
        Ok(())
    } else {
        Err(io::Error::other("file identity changed"))
    }
}

#[cfg(windows)]
fn verify(path: &Path, expected: &File) -> io::Result<()> {
    use std::os::windows::fs::OpenOptionsExt;
    use std::os::windows::io::AsRawHandle;
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::Storage::FileSystem::{
        FILE_FLAG_OPEN_REPARSE_POINT, FILE_ID_INFO, FileIdInfo, GetFileInformationByHandleEx,
    };

    fn identity(file: &File) -> io::Result<FILE_ID_INFO> {
        let mut id = FILE_ID_INFO::default();
        let size = u32::try_from(size_of::<FILE_ID_INFO>()).unwrap();
        // SAFETY: the borrowed handle stays live, and id is a writable
        // FileIdInfo buffer of exactly the size supplied.
        unsafe {
            GetFileInformationByHandleEx(
                HANDLE(file.as_raw_handle()),
                FileIdInfo,
                (&raw mut id).cast(),
                size,
            )
        }
        .map_err(io::Error::other)?;
        Ok(id)
    }

    let found = File::options()
        .read(true)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0)
        .open(path)?;
    if found.metadata()?.is_file() && identity(&found)? == identity(expected)? {
        Ok(())
    } else {
        Err(io::Error::other("file identity changed"))
    }
}

#[cfg(test)]
mod tests {
    use std::io::BufWriter;

    use markshot::image_io::{ColorSpace, SourceImage, decode_png};
    use serde_json::{Value, json};
    use tempfile::TempDir;

    use super::super::{Meta, Rotation};
    use super::*;

    fn paths() -> (TempDir, PathBuf, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("shot.png");
        let state = dir.path().join("capture.json");
        (dir, out, state)
    }

    fn shot() -> Shot {
        Shot {
            meta: Meta {
                size: [12, 10],
                rotation: Rotation::R90,
                stable_id: Some("monitor-a".into()),
                number: Some(2),
                scale: Some(1.25),
            },
            region: [4, 6, 2, 1],
            image: SourceImage {
                width: 2,
                height: 1,
                rgba: vec![1, 2, 3, 255, 10, 20, 30, 255],
                dpi: Some(144.0),
                icc: None,
                color_space: ColorSpace::Srgb,
            },
        }
    }

    #[test]
    fn replacement_survives_rollback() -> Result<()> {
        let (dir, out, state) = paths();
        let old = b"old state";
        fs::write(&state, old).unwrap();
        let pending = Store::prepare(&out, &state)?.publish_png(shot())?;
        fs::remove_file(pending.repeat.path()).unwrap();
        fs::rename(&out, dir.path().join("original.png")).unwrap();
        fs::write(&out, b"replacement").unwrap();
        let mut stdout = Vec::new();
        let error = pending.commit(&mut stdout).unwrap_err();
        assert!(error.contains("cleanup"));
        assert_eq!(fs::read(&out).unwrap(), b"replacement");
        assert_eq!(fs::read(&state).unwrap(), old);
        assert_eq!(stdout, b"");
        Ok(())
    }

    #[test]
    fn broken_report() -> Result<()> {
        let (dir, out, state) = paths();
        let (reader, writer) = io::pipe().unwrap();
        drop(reader);
        // The report fits in the buffer: the broken pipe is observed only on flush.
        let broken_error = Store::prepare(&out, &state)?
            .publish(shot(), &mut BufWriter::new(writer))
            .unwrap_err();
        assert!(broken_error.contains("remain committed"));
        let committed = fs::read(&out).unwrap();
        assert_eq!(decode_png(&committed).unwrap().dpi, Some(90.0));
        let saved = Store::prepare(&dir.path().join("next.png"), &state)?.load()?;
        assert_eq!(saved.stable_id, "monitor-a");
        assert_eq!(saved.size, [12, 10]);
        assert_eq!(saved.region, [4, 6, 2, 1]);
        assert_eq!(saved.rotation, Rotation::R90);
        assert_eq!(Some(saved.scale), Some(1.25));
        Ok(())
    }

    #[test]
    fn unknown_identity_invalidates_repeat() -> Result<()> {
        let (dir, out, state) = paths();
        let mut stdout = Vec::new();
        Store::prepare(&out, &state)?.publish(shot(), &mut stdout)?;
        let report: Value = serde_json::from_slice(&stdout).unwrap();
        assert_eq!(
            report,
            json!({"width":2,"height":1,"region":[4,6,2,1],"display":2,"scale":1.25})
        );
        let mut unknown = shot();
        unknown.meta.stable_id = None;
        unknown.meta.number = None;
        unknown.meta.scale = None;
        let other = dir.path().join("other.png");
        let next = dir.path().join("next.png");
        stdout.clear();
        Store::prepare(&other, &state)?.publish(unknown, &mut stdout)?;
        let report: Value = serde_json::from_slice(&stdout).unwrap();
        assert_eq!(report.get("scale"), Some(&Value::Null));
        assert_eq!(report.get("display"), Some(&Value::Null));
        let unscaled = fs::read(&other).unwrap();
        assert_eq!(decode_png(&unscaled).unwrap().dpi, None);
        assert!(Store::prepare(&next, &state)?.load().is_err());
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 3);
        Ok(())
    }

    #[test]
    fn missing_scale_or_identity_alone_prevents_replay() -> Result<()> {
        for missing_scale in [true, false] {
            let (dir, out, state) = paths();
            let mut partial = shot();
            if missing_scale {
                partial.meta.scale = None;
            } else {
                partial.meta.stable_id = None;
            }
            Store::prepare(&out, &state)?.publish(partial, &mut io::sink())?;
            let png = decode_png(&fs::read(&out).unwrap()).unwrap();
            assert_eq!(png.dpi, (!missing_scale).then_some(90.0));
            assert!(
                Store::prepare(&dir.path().join("next.png"), &state)?
                    .load()
                    .is_err()
            );
        }
        Ok(())
    }

    #[test]
    fn missing_or_malformed_state_cannot_be_replayed() -> Result<()> {
        let (_dir, out, state) = paths();
        assert!(Store::prepare(&out, &state)?.load().is_err());
        fs::write(&state, b"{broken").unwrap();
        assert!(Store::prepare(&out, &state)?.load().is_err());
        for (key, invalid) in [
            ("stable_id", json!("")),
            ("scale", json!(0)),
            ("region", json!([11, 0, 2, 1])),
            ("rotation", json!("tilted")),
            ("credentials", json!(true)),
        ] {
            let mut record = serde_json::to_value(Record::from_shot(&shot())).unwrap();
            record[key] = invalid;
            fs::write(&state, serde_json::to_vec(&record).unwrap()).unwrap();
            assert!(
                Store::prepare(&out, &state)?.load().is_err(),
                "accepted invalid {key}"
            );
        }
        Ok(())
    }

    #[test]
    fn preflight_rejects_aliases_and_unusable_destinations() {
        let (dir, out, state) = paths();
        let child = dir.path().join("child");
        fs::create_dir(&child).unwrap();
        assert!(Store::prepare(&state, &state).is_err());
        assert!(Store::prepare(&child.join("../capture.json"), &state).is_err());
        assert!(Store::prepare(&out, &out.join("capture.json")).is_err());
        assert!(!out.exists());
        assert!(Store::prepare(&out.join("missing.png"), &state).is_err());
        assert!(Store::prepare(&out, &child).is_err());
        fs::write(&state, b"old").unwrap();
        fs::hard_link(&state, &out).unwrap();
        assert!(Store::prepare(&out, &state).is_err());
        assert_eq!(fs::read(&state).unwrap(), b"old");
    }

    #[cfg(unix)]
    #[test]
    fn symlinks_do_not_redirect_output_state_or_cleanup() -> Result<()> {
        use std::os::unix::fs::symlink;

        let (dir, out, state) = paths();
        let alias = dir.path().join("alias");
        symlink(dir.path(), &alias).unwrap();
        assert!(Store::prepare(&alias.join("capture.json"), &state).is_err());
        symlink(&state, &out).unwrap();
        assert!(Store::prepare(&out, &state).is_err());
        fs::remove_file(&out).unwrap();
        symlink(&out, &state).unwrap();
        assert!(Store::prepare(&out, &state).is_err());
        fs::remove_file(&state).unwrap();
        let pending = Store::prepare(&out, &state)?.publish_png(shot())?;
        let moved = dir.path().join("moved.png");
        fs::rename(&out, &moved).unwrap();
        symlink(&moved, &out).unwrap();
        fs::remove_file(pending.repeat.path()).unwrap();
        assert!(pending.commit(&mut io::sink()).is_err());
        assert_eq!(fs::read_link(&out).unwrap(), moved);
        Ok(())
    }

    #[test]
    fn cancellation_and_output_collision_leave_state_alone() -> Result<()> {
        let (dir, out, state) = paths();
        fs::write(&state, b"old").unwrap();
        drop(Store::prepare(&out, &state)?);
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
        let store = Store::prepare(&out, &state)?;
        fs::write(&out, b"existing").unwrap();
        let mut stdout = Vec::new();
        assert!(store.publish(shot(), &mut stdout).is_err());
        assert_eq!(stdout, b"");
        assert_eq!(fs::read(&out).unwrap(), b"existing");
        assert_eq!(fs::read(&state).unwrap(), b"old");
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 2);
        Ok(())
    }

    #[test]
    fn substituted_png_stage_is_neither_published_nor_removed() -> Result<()> {
        let (_dir, out, state) = paths();
        fs::write(&state, b"old").unwrap();
        let store = Store::prepare(&out, &state)?;
        let name = store.png.path().to_owned();
        let moved = name.with_extension("moved");
        fs::rename(&name, &moved).unwrap();
        fs::write(&name, b"substitute").unwrap();
        let mut stdout = Vec::new();
        assert!(store.publish(shot(), &mut stdout).is_err());
        assert_eq!(stdout, b"");
        assert!(!out.exists());
        assert_eq!(fs::read(&state).unwrap(), b"old");
        assert_eq!(fs::read(name).unwrap(), b"substitute");
        assert_eq!(fs::read(moved).unwrap(), b"");
        Ok(())
    }

    #[test]
    fn substituted_repeat_stage_rolls_back_without_deleting_the_substitute() -> Result<()> {
        let (_dir, out, state) = paths();
        fs::write(&state, b"old").unwrap();
        let pending = Store::prepare(&out, &state)?.publish_png(shot())?;
        let name = pending.repeat.path().to_owned();
        fs::rename(&name, name.with_extension("moved")).unwrap();
        fs::write(&name, b"substitute").unwrap();
        let mut stdout = Vec::new();
        assert!(pending.commit(&mut stdout).is_err());
        assert_eq!(stdout, b"");
        assert!(!out.exists());
        assert_eq!(fs::read(&state).unwrap(), b"old");
        assert_eq!(fs::read(name).unwrap(), b"substitute");
        Ok(())
    }

    #[test]
    fn cancellation_leaves_substituted_stage_and_unexpected_contents() -> Result<()> {
        let (_dir, out, state) = paths();
        let store = Store::prepare(&out, &state)?;
        let name = store.repeat.path().to_owned();
        let other = name.with_file_name("keep");
        fs::rename(&name, &other).unwrap();
        fs::write(&name, b"substitute").unwrap();
        drop(store);
        assert_eq!(fs::read(name).unwrap(), b"substitute");
        assert!(other.is_file());
        assert!(!out.exists());
        assert!(!state.exists());
        Ok(())
    }

    #[test]
    fn last_publication_wins_for_existing_repeat_state() -> Result<()> {
        let (dir, out, state) = paths();
        Store::prepare(&out, &state)?.publish(shot(), &mut io::sink())?;
        let last = Store::prepare(&dir.path().join("last.png"), &state)?;
        let first = Store::prepare(&dir.path().join("first.png"), &state)?;
        assert_eq!(last.load()?.region, [4, 6, 2, 1]);
        assert_eq!(first.load()?.region, [4, 6, 2, 1]);
        let mut intermediate = shot();
        intermediate.region = [1, 2, 2, 1];
        first.publish(intermediate, &mut io::sink())?;
        assert_eq!(last.load()?.region, [1, 2, 2, 1]);
        let mut changed = shot();
        changed.region = [2, 3, 2, 1];
        last.publish(changed, &mut io::sink())?;
        let saved = Store::prepare(&dir.path().join("next.png"), &state)?.load()?;
        assert_eq!(saved.region, [2, 3, 2, 1]);
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn repeat_rejects_a_symlink_substituted_after_preflight() -> Result<()> {
        let (dir, out, state) = paths();
        Store::prepare(&out, &state)?.publish(shot(), &mut io::sink())?;
        let store = Store::prepare(&dir.path().join("next.png"), &state)?;
        assert_eq!(store.load()?.region, [4, 6, 2, 1]);
        let moved = dir.path().join("moved.json");
        fs::rename(&state, &moved).unwrap();
        std::os::unix::fs::symlink(&moved, &state).unwrap();
        assert!(store.load().is_err());
        Ok(())
    }

    #[test]
    fn newly_created_state_is_not_overwritten_or_reported_as_ours() -> Result<()> {
        let (dir, out, _) = paths();
        let state = dir.path().join("markshot/capture.json");
        let store = Store::prepare(&out, &state)?;
        fs::write(&state, b"another capture").unwrap();
        let mut stdout = Vec::new();
        assert!(store.publish(shot(), &mut stdout).is_err());
        assert_eq!(stdout, b"");
        assert!(!out.exists());
        assert_eq!(fs::read(&state).unwrap(), b"another capture");
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
        assert_eq!(fs::read_dir(state.parent().unwrap()).unwrap().count(), 1);
        Ok(())
    }

    #[test]
    fn encoding_failure_keeps_both_destinations_untouched() -> Result<()> {
        let (dir, out, state) = paths();
        fs::write(&state, b"old").unwrap();
        let mut malformed = shot();
        malformed.image.rgba.pop();
        let mut stdout = Vec::new();
        assert!(
            Store::prepare(&out, &state)?
                .publish(malformed, &mut stdout)
                .is_err()
        );
        assert_eq!(stdout, b"");
        assert!(!out.exists());
        assert_eq!(fs::read(&state).unwrap(), b"old");
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
        Ok(())
    }

    #[test]
    fn state_failure_removes_our_png_and_stages() -> Result<()> {
        let (dir, out, state) = paths();
        fs::write(&state, b"old").unwrap();
        let pending = Store::prepare(&out, &state)?.publish_png(shot())?;
        fs::remove_file(pending.repeat.path()).unwrap();
        let mut stdout = Vec::new();
        assert!(pending.commit(&mut stdout).is_err());
        assert_eq!(stdout, b"");
        assert!(!out.exists());
        assert_eq!(fs::read(&state).unwrap(), b"old");
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
        Ok(())
    }

    #[test]
    fn cleanup_warns_for_retained_paths_but_not_missing_ones() {
        let (dir, missing, _) = paths();
        let mut stderr = Vec::new();
        let absent = fs::remove_file(&missing).unwrap_err();
        report_cleanup(&mut stderr, &missing, &absent);
        assert_eq!(stderr, b"");

        let occupied = dir.path().join("private");
        fs::create_dir(&occupied).unwrap();
        fs::write(occupied.join("keep"), b"replacement").unwrap();
        let error = fs::remove_dir(&occupied).unwrap_err();
        report_cleanup(&mut stderr, &occupied, &error);
        let warning = String::from_utf8(stderr).unwrap();
        assert!(warning.starts_with("error: capture:"));
        assert!(warning.contains(&occupied.display().to_string()));
        assert!(warning.contains(&error.to_string()));
    }

    #[test]
    fn occupied_quarantine_is_reported_without_overwriting_it() -> Result<()> {
        let (_dir, out, state) = paths();
        let pending = Store::prepare(&out, &state)?.publish_png(shot())?;
        let held = pending.png.dir.path.join("held");
        fs::write(&held, b"unexpected").unwrap();
        fs::remove_file(pending.repeat.path()).unwrap();
        let error = pending.commit(&mut io::sink()).unwrap_err();
        assert!(error.contains("cleanup"));
        assert_eq!(fs::read(&held).unwrap(), b"unexpected");
        assert_eq!(decode_png(&fs::read(out).unwrap()).unwrap().dpi, Some(90.0));
        Ok(())
    }

    #[test]
    fn quarantine_restores_a_racing_replacement_without_overwrite() {
        let (dir, out, _) = paths();
        let expected = Stage::new(&out).unwrap();
        fs::write(&out, b"replacement").unwrap();
        // The public path changed between the first identity check and the move.
        assert!(quarantine(&out, &expected).is_err());
        assert_eq!(fs::read(&out).unwrap(), b"replacement");
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 2);

        // A second replacement now occupies the public name during restoration.
        let private = tempfile::tempdir_in(dir.path()).unwrap().keep();
        let held = private.join("held");
        fs::rename(&out, &held).unwrap();
        fs::write(&out, b"newer").unwrap();
        let error = discard_or_restore(&held, &out, &expected.file).unwrap_err();
        assert!(error.contains(&held.display().to_string()));
        assert_eq!(fs::read(&held).unwrap(), b"replacement");
        assert_eq!(fs::read(&out).unwrap(), b"newer");
    }
}
