//! Offline replay using the same engine as the desktop application.
use std::{
    env,
    fs::File,
    io::{self, Read, Write},
    path::Path,
};
use veyra_dsp::native::{Engine, QueryStats, Result};

fn main() -> Result<()> {
    let args: Vec<_> = env::args_os().skip(1).collect();
    let stereo = args.len() == 4 && args[3] == "--stereo";
    if (args.len() != 3 && !stereo) || !(args[1] == "music" || args[1] == "game") {
        return Err(
            "usage: veyra-probe <resources.json> <music|game> <11025Hz.f32le|-> [--stereo]".into(),
        );
    }
    let mut engine = Engine::open(Path::new(&args[0]), args[1] == "music")?;
    let lag_ms = match env::var("VEYRA_PROBE_LAG_MS") {
        Ok(value) if stereo => value.parse::<u32>()?,
        Ok(_) => return Err("simulated lag requires --stereo".into()),
        Err(env::VarError::NotPresent) => 0,
        Err(e) => return Err(e.into()),
    };
    let mut stats = QueryStats::default();
    let mut input: Box<dyn Read> = if args[2] == "-" {
        Box::new(io::stdin().lock())
    } else {
        Box::new(File::open(&args[2])?)
    };
    let mut output = io::stdout().lock();
    let mut buf = [0u8; 16384];
    let mut pending = 0;
    loop {
        let n = input.read(&mut buf[pending..])?;
        if n == 0 {
            if pending != 0 {
                return Err("truncated float32 frame".into());
            }
            break;
        }
        let total = n + pending;
        pending = total % if stereo { 8 } else { 4 };
        let pcm: Vec<_> = buf[..total - pending]
            .as_chunks::<4>()
            .0
            .iter()
            .map(|v| f32::from_le_bytes(*v))
            .collect();
        for row in if stereo {
            engine.push_stereo_live(&pcm, u64::from(lag_ms) * 1000, &mut stats)?
        } else {
            engine.push(&pcm)?
        } {
            serde_json::to_writer(&mut output, &row)?;
            writeln!(output)?;
        }
        buf.copy_within(total - pending..total, 0);
    }
    if stereo {
        eprintln!(
            "lag_ms={lag_ms} police_probes={} rescues={} skipped={}",
            stats.police_probes, stats.rescues, stats.skipped
        );
    }
    Ok(())
}
