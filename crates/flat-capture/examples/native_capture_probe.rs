use flat_capture::{
    detect_native_capture_capability, HybridCaptureSource, NativeCaptureConfig,
    NativeCaptureTarget, VideoSource,
};
use std::time::Instant;
fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args = std::env::args().skip(1).collect::<Vec<_>>();
    let [spec, w, h, fps, count, path] = args.as_slice() else {
        return Err("expected SPEC WIDTH HEIGHT FPS FRAMES OUT.png".into());
    };
    let count = count.parse::<u32>()?;
    if count == 0 {
        return Err("FRAMES must be positive".into());
    }
    let config = NativeCaptureConfig::new(
        NativeCaptureTarget::parse(spec)?,
        w.parse()?,
        h.parse()?,
        fps.parse()?,
    );
    println!("capability {:?}", detect_native_capture_capability());
    let mut source = HybridCaptureSource::open(config, None)?;
    let mut state = source.state();
    println!("state {state:?}");
    let mut previous = None;
    let (mut min, mut max, mut total) = (f64::MAX, 0f64, 0f64);
    for i in 0..count {
        let frame = source.capture_frame();
        if state != source.state() {
            state = source.state();
            println!("state {state:?}")
        }
        let frame = frame?;
        let now = Instant::now();
        if let Some(prev) = previous.replace(now) {
            let ms = now.duration_since(prev).as_secs_f64() * 1000.;
            min = min.min(ms);
            max = max.max(ms);
            total += ms
        }
        if i == count - 1 {
            frame.save_png(path)?
        }
    }
    if count > 1 {
        println!(
            "interval ms min {min:.3} mean {:.3} max {max:.3}",
            total / f64::from(count - 1)
        )
    }
    println!("{:?}", source.stats());
    Ok(())
}
