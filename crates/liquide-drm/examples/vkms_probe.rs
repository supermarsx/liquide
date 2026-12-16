//! Exercise two real flips on an explicitly selected, initially idle VKMS
//! device. This executable refuses physical GPUs and never runs by default.

#[cfg(target_os = "linux")]
fn main() -> Result<(), Box<dyn std::error::Error>> {
    use liquide_drm::virtual_kms::VirtualKmsSession;
    use std::{io, path::PathBuf};
    let mut args = std::env::args_os().skip(1);
    let path = args
        .next()
        .filter(|_| args.next().is_none())
        .map(PathBuf::from)
        .ok_or_else(|| io::Error::other("usage: vkms_probe /dev/dri/cardN"))?;
    let mut session = VirtualKmsSession::open(&path)?;
    let (width, height) = session.dimensions();
    let stride = width as usize * 4;
    let len = stride
        .checked_mul(height as usize)
        .ok_or_else(|| io::Error::other("mode too large"))?;
    let mut pixels = vec![0; len];
    let mut earlier = None;
    for color in [[0xDD, 0x55, 0x11, 0xFF], [0x33, 0xCC, 0x55, 0xFF]] {
        for p in pixels.chunks_exact_mut(4) {
            p.copy_from_slice(&color);
        }
        let proof = session.submit_probe_frame(&pixels, stride)?;
        if let Some(prior) = earlier {
            if prior == proof.framebuffer_id {
                return Err(
                    io::Error::other("expected the second flip to switch framebuffer IDs").into(),
                );
            }
        }
        println!(
            "KMS flipped framebuffer {} with cookie {} at refresh sequence {}",
            proof.framebuffer_id.0, proof.cookie, proof.kernel_sequence
        );
        earlier = Some(proof.framebuffer_id);
    }
    session.shutdown()?;
    println!("Virtual CRTC restored to inactive");
    Ok(())
}

#[cfg(not(target_os = "linux"))]
fn main() {
    eprintln!("vkms_probe is Linux-only");
    std::process::exit(2);
}
