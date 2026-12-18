//! A public placement challenge, never drawn into the frozen image. A
//! conforming compositor must show the same candidate surface in the approved
//! stream. A deliberately relayed or projected desktop is outside this model.

use std::fs::File;
use std::io::Read;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use tiny_skia::PixmapMut;

use super::{Result, frame};

const COLS: u32 = 16;
const ROWS: u32 = 8;
const UNVERIFIED: &str =
    "cannot verify the preview on the approved monitor; use --region with --allow-prompt";

pub(super) struct Proof {
    nonce: [u8; 16],
    deadline: OnceLock<Instant>,
    matched: AtomicBool,
}

impl Proof {
    pub(super) fn new() -> Result<Self> {
        let mut nonce = [0; 16];
        File::open("/dev/urandom")
            .and_then(|mut file| file.read_exact(&mut nonce))
            .map_err(|_| "cannot generate a fresh monitor challenge")?;
        Ok(Self::with_nonce(nonce))
    }

    pub(super) fn with_nonce(nonce: [u8; 16]) -> Self {
        Self {
            nonce,
            deadline: OnceLock::new(),
            matched: AtomicBool::new(false),
        }
    }

    fn level(&self, col: u32, row: u32) -> u8 {
        let bit = row * COLS + col;
        if self.nonce[(bit / 8) as usize] & (1 << (bit % 8)) == 0 {
            112
        } else {
            136
        }
    }

    fn check_size([w, h]: [u32; 2]) -> Result<()> {
        frame::rgba_len([w, h])?;
        if w < 4 * COLS || h < 4 * ROWS {
            return Err(UNVERIFIED.into());
        }
        Ok(())
    }

    pub(super) fn paint(&self, dst: &mut PixmapMut<'_>) -> Result<()> {
        let (w, h) = (dst.width(), dst.height());
        Self::check_size([w, h])?;
        let stride = w as usize * 4;
        let bytes = dst.data_mut();
        for row in 0..ROWS {
            let top = (row * h / ROWS) as usize * stride;
            let bottom = ((row + 1) * h / ROWS) as usize * stride;
            let (first, rest) = bytes[top..bottom].split_at_mut(stride);
            for col in 0..COLS {
                let left = (col * w / COLS) as usize * 4;
                let right = ((col + 1) * w / COLS) as usize * 4;
                let v = self.level(col, row);
                first[left..right]
                    .as_chunks_mut::<4>()
                    .0
                    .fill([v, v, v, 255]);
            }
            for line in rest.chunks_exact_mut(stride) {
                line.copy_from_slice(first);
            }
        }
        Ok(())
    }

    // Arm just before submit: a static desktop may deliver exactly one update.
    pub(super) fn arm(&self) {
        self.deadline
            .get_or_init(|| Instant::now() + Duration::from_secs(3));
    }

    pub(super) fn pending(&self) -> bool {
        !self.matched.load(Ordering::Acquire)
            && self.deadline.get().is_some_and(|end| Instant::now() < *end)
    }

    // Sample one interior pixel per cell in viewing orientation. Never collect
    // partial matches across frames. The two tolerance bands do not overlap.
    pub(super) fn matches(
        &self,
        [w, h]: [u32; 2],
        mut rgb: impl FnMut(u32, u32) -> Result<[u8; 3]>,
    ) -> Result<bool> {
        Self::check_size([w, h])?;
        for row in 0..ROWS {
            let y = (2 * row + 1) * h / (2 * ROWS);
            for col in 0..COLS {
                let x = (2 * col + 1) * w / (2 * COLS);
                let expected = self.level(col, row);
                if rgb(x, y)?.into_iter().any(|v| v.abs_diff(expected) > 4) {
                    return Ok(false);
                }
            }
        }
        Ok(true)
    }

    pub(super) fn accept(&self) {
        if self.deadline.get().is_some_and(|end| Instant::now() < *end) {
            self.matched.store(true, Ordering::Release);
        }
    }

    fn status(&self, now: Instant) -> Result<bool> {
        if self.matched.load(Ordering::Acquire) {
            return Ok(true);
        }
        if self.deadline.get().is_none_or(|end| now >= *end) {
            return Err(UNVERIFIED.into());
        }
        Ok(false)
    }

    pub(super) fn confirmed(&self) -> Result<bool> {
        self.status(Instant::now())
    }

    pub(super) fn require(&self) -> Result<()> {
        if !self.confirmed()? {
            return Err(UNVERIFIED.into());
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wrong_marker_never_unlocks_private_pixels() -> Result<()> {
        let expected = Proof::with_nonce([0x55; 16]);
        let mut different = [0x55; 16];
        different[15] ^= 0x80;
        let wrong = Proof::with_nonce(different);
        let mut bytes = vec![0; 113 * 79 * 4];
        let mut surface = PixmapMut::from_bytes(&mut bytes, 113, 79).unwrap();
        wrong.paint(&mut surface)?;
        assert!(
            bytes
                .as_chunks::<4>()
                .0
                .iter()
                .all(|p| p[3] == 255 && p[0] == p[1] && p[1] == p[2])
        );
        let sample = |x: u32, y: u32| {
            let offset = (y as usize * 113 + x as usize) * 4;
            Ok(bytes[offset..offset + 3].try_into().unwrap())
        };
        assert!(!expected.matches([113, 79], sample)?);
        assert!(wrong.matches([113, 79], sample)?);
        Ok(())
    }

    #[test]
    fn no_confirmation_fails_closed() -> Result<()> {
        let proof = Proof::with_nonce([5; 16]);
        proof.accept(); // A stale update before submission is not evidence.
        assert!(proof.confirmed().is_err());
        let before = Instant::now();
        proof.arm();
        let deadline = *proof.deadline.get().unwrap();
        assert!(!proof.status(before)?);
        assert!(proof.status(deadline).is_err());
        assert!(proof.require().is_err());
        Ok(())
    }
}
