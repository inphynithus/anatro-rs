use anatro_rs::domain::audio::AudioBuffer;
use anatro_rs::domain::traits::Fingerprinter;
use anatro_rs::infrastructure::chromaprint::ChromaprintAdapter;
use anyhow::Result;

const RATE: usize = 11_025;

// Integer-only synthesis keeps the PCM identical across platforms. Two voices
// change notes independently to avoid the ambiguous matches of a steady tone.
fn melody(mut seed: u32, seconds: usize) -> Vec<i16> {
    let mut voices = [(0, 0); 2];
    (0..RATE * seconds)
        .map(|i| {
            let mut sample = 0;
            for (voice, (phase, hz)) in voices.iter_mut().enumerate() {
                if i % (RATE / (3 + voice * 2)) == 0 {
                    seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
                    *hz = 150 + (seed >> 16) as usize % 1600;
                }
                *phase = (*phase + *hz) % RATE;
                sample += (2 * *phase as i32 - RATE as i32).abs() - RATE as i32 / 2;
            }
            sample as i16
        })
        .collect()
}

#[test]
fn native_fingerprint_parity() -> Result<()> {
    let audio = AudioBuffer::new(melody(11, 16), RATE as u32, 1);
    let actual = ChromaprintAdapter::new().generate_fingerprint(&audio)?;
    let native: Vec<u32> = serde_json::from_str(include_str!("fixtures/chromaprint-1.6.2.json"))?;
    let errors: Vec<_> = native
        .iter()
        .zip(&actual)
        .map(|(a, b)| (a ^ b).count_ones())
        .collect();
    let changed = errors.iter().filter(|&&n| n > 0).count();
    let bits: u32 = errors.iter().sum();
    assert!(
        actual.len() == native.len() && changed == 0,
        "expected {} ticks, got {}. {changed} differing ticks, {bits} flipped bits over {} aligned ticks",
        native.len(),
        actual.len(),
        errors.len()
    );
    Ok(())
}

mod cli {
    use super::*;
    use anyhow::{Context, ensure};
    use std::fs;
    use std::path::Path;
    use std::process::Command;

    // Start positions are in input samples. Use the same themes over different
    // backgrounds so a successful match cannot rely on adjacent material.
    fn episode(seed: u32, intro: Option<usize>, outro: Option<usize>) -> Vec<i16> {
        let mut pcm = melody(seed, 96);
        for (start, theme) in [(intro, 11), (outro, 22)] {
            if let Some(start) = start {
                let samples = melody(theme, 16);
                pcm[start..start + samples.len()].copy_from_slice(&samples);
            }
        }
        pcm
    }

    fn encode(path: &Path, pcm: &[i16], codec: &str, rate: u32) -> Result<()> {
        let raw = path.with_extension("pcm");
        let bytes: Vec<_> = pcm.iter().flat_map(|s| s.to_le_bytes()).collect();
        fs::write(&raw, bytes)?;
        let status = Command::new("ffmpeg")
            .args([
                "-v",
                "error",
                "-f",
                "s16le",
                "-ar",
                &RATE.to_string(),
                "-ac",
                "1",
                "-i",
            ])
            .arg(&raw)
            .args(["-ar", &rate.to_string(), "-c:a", codec])
            .arg(path)
            .status()
            .context("install FFmpeg to run synthetic CLI tests")?;
        ensure!(status.success(), "encoding {} failed", path.display());
        Ok(())
    }

    #[test]
    #[ignore = "requires FFmpeg, run with --release"]
    fn delayed_audio_keeps_the_video_timeline_across_blocks() -> Result<()> {
        let workspace = tempfile::tempdir()?;
        let root = workspace.path();
        for (name, start) in [("reference", 4), ("target", 54)] {
            let mut pcm = episode(1, Some(start * RATE), None);
            pcm.resize(300 * RATE, 0);
            let original = root.join(format!("{name}-audio.mkv"));
            encode(&original, &pcm, "flac", 48_000)?;
            // A video stream at zero gives the MKV a seekable first cluster
            // before the first audio packet, just like the delayed source.
            let status = Command::new("ffmpeg")
                .args([
                    "-v",
                    "error",
                    "-f",
                    "lavfi",
                    "-i",
                    "color=s=32x32:r=1:d=307",
                ])
                .args(["-itsoffset", "6.212", "-i"])
                .arg(original)
                .args(["-c:v", "ffv1", "-c:a", "copy"])
                .arg(root.join(format!("{name}.mkv")))
                .status()?;
            ensure!(status.success(), "cannot create delayed audio");
        }
        for progressive in [false, true] {
            let mut cmd = Command::new(env!("CARGO_BIN_EXE_anatro-rs"));
            cmd.env("XDG_CONFIG_HOME", root)
                .env("HOME", root)
                .env("APPDATA", root)
                .args(["scan", "--file"])
                .arg(root.join("target.mkv"))
                .arg("--sample-reference")
                .arg(root.join("reference.mkv"))
                .args(["--sample-intro", "10.212", "--track", "0", "--json"]);
            if progressive {
                cmd.arg("--progressive");
            }
            let output = cmd.output()?;
            ensure!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
            let report: serde_json::Value = serde_json::from_slice(&output.stdout)?;
            let t = report["files"][0]["intro_start"]
                .as_f64()
                .context("intro missing")?;
            assert!(
                (t - 60.212).abs() < 0.01,
                "progressive={progressive}, got {t}"
            );
        }
        Ok(())
    }

    #[test]
    #[ignore = "requires FFmpeg, run with --release"]
    fn progressive_search_crosses_boundaries_and_learns_between_batches() -> Result<()> {
        let workspace = tempfile::tempdir()?;
        let root = workspace.path();
        let targets = root.join("episodes");
        fs::create_dir(&targets)?;
        // The default intro range is 0..75 s. One sample straddles 25 s,
        // and the last third becomes more likely after the first eight files.
        let write = |path: &Path, start: Option<usize>| -> Result<()> {
            let mut pcm = episode(77, start.map(|s| s * RATE), None);
            pcm.resize(300 * RATE, 0);
            encode(path, &pcm, "flac", 48_000)
        };
        let reference = root.join("ref.mkv");
        write(&reference, Some(4))?;
        write(&targets.join("00.mkv"), Some(22))?;
        write(&targets.join("01.mkv"), Some(54))?;
        for i in 2..=8 {
            fs::hard_link(targets.join("01.mkv"), targets.join(format!("{i:02}.mkv")))?;
        }
        write(&targets.join("09.mkv"), None)?;
        let scan = |threads: &str| -> Result<serde_json::Value> {
            let result = Command::new(env!("CARGO_BIN_EXE_anatro-rs"))
                .env("XDG_CONFIG_HOME", root)
                .env("HOME", root)
                .env("APPDATA", root)
                .env(
                    "RUST_LOG",
                    "anatro_rs::domain::progressive=debug,anatro_rs::domain::scanner=warn",
                )
                .args(["scan", "--target"])
                .arg(&targets)
                .arg("--sample-reference")
                .arg(&reference)
                .args([
                    "--sample-intro",
                    "4",
                    "--progressive",
                    "--json",
                    "--track",
                    "0",
                    "--threads",
                    threads,
                ])
                .output()?;
            let log = String::from_utf8_lossy(&result.stderr);
            ensure!(result.status.success() && !log.contains("WARN"), "{log}");
            // One boundary hit, seven third-block hits, a learned first hit
            // and an exhaustive miss. No full-window retries are needed.
            assert_eq!(
                log.matches("Progressive search").count(),
                1 + 7 * 3 + 1 + 3,
                "{log}"
            );
            Ok(serde_json::from_slice(&result.stdout)?)
        };
        let report = scan("4")?;
        assert_eq!(report, scan("1")?);
        let files = report["files"].as_array().context("missing results")?;
        assert_eq!(files.len(), 10);
        for (i, file) in files.iter().take(9).enumerate() {
            let expected = if i == 0 { 22.0 } else { 54.0 };
            let actual = file["intro_start"].as_f64().context("intro missed")?;
            assert!((actual - expected).abs() < 0.01, "{file}");
        }
        assert!(files[9]["intro_start"].is_null());
        Ok(())
    }

    #[test]
    #[ignore = "requires FFmpeg, run with --release"]
    fn reuse_reference_in_batch() -> Result<()> {
        let workspace = tempfile::tempdir()?;
        let root = workspace.path();
        encode(
            &root.join("02.mkv"),
            &episode(1, Some(4 * RATE), Some(76 * RATE)),
            "flac",
            48_000,
        )?;
        encode(
            &root.join("01.mkv"),
            &episode(2, None, None),
            "flac",
            48_000,
        )?;
        let scan = |threads: &str| -> Result<serde_json::Value> {
            let output = Command::new(env!("CARGO_BIN_EXE_anatro-rs"))
                .env("XDG_CONFIG_HOME", root)
                .env("HOME", root)
                .env("APPDATA", root)
                .env("RUST_LOG", "anatro_rs::domain::scanner=debug")
                .args(["scan", "--target"])
                .arg(root)
                .args([
                    "--sample-reference",
                    "02.mkv",
                    "--sample-intro",
                    "4",
                    "--sample-outro",
                    "76",
                    "--offset",
                    "0.5",
                    "--track",
                    "0",
                    "--threads",
                    threads,
                    "--json",
                ])
                .output()?;
            let log = String::from_utf8_lossy(&output.stderr);
            ensure!(output.status.success(), "{log}");
            assert_eq!(log.matches("Reusing reference segment").count(), 2);
            let report: serde_json::Value = serde_json::from_slice(&output.stdout)?;
            Ok(report)
        };
        let report = scan("1")?;
        assert_eq!(scan("2")?, report);
        let files = report["files"].as_array().context("missing files")?;
        assert_eq!(files.len(), 2);
        assert_eq!(files[0]["filename"], "01.mkv");
        assert!(files[0]["intro_start"].is_null());
        assert!(files[0]["outro_start"].is_null());
        assert_eq!(files[1]["filename"], "02.mkv");
        assert_eq!(files[1]["intro_start"], 4.5);
        assert_eq!(files[1]["outro_start"], 76.5);
        Ok(())
    }

    #[test]
    #[ignore = "requires FFmpeg, run with --release"]
    fn scan_synthetic_episodes() -> Result<()> {
        for rate in [44_100, 48_000, 24_000, 22_050, 96_000, 32_000] {
            println!("Source rate {rate} Hz");
            scan_at_rate(rate).with_context(|| format!("scanning {rate} Hz episodes"))?;
        }
        Ok(())
    }

    fn scan_at_rate(rate: u32) -> Result<()> {
        let workspace = tempfile::tempdir()?;
        let root = workspace.path();
        let targets = root.join("episodes");
        fs::create_dir(&targets)?;
        // The external reference deliberately shares a basename with a target.
        let reference = root.join("shifted.mkv");
        encode(
            &reference,
            &episode(1, Some(4 * RATE), Some(76 * RATE)),
            "flac",
            rate,
        )?;

        let early = 6 * RATE + 4100;
        let late = 79 * RATE + 5200;
        let cases = [
            ("shifted.mkv", Some(early), Some(late)),
            ("lossy.mp4", Some(early), Some(late)),
            ("quiet-noisy.mkv", Some(0), None),
            ("outro-only.mkv", None, Some(72 * RATE)),
            ("unrelated.mkv", None, None),
            ("silence.mkv", None, None),
        ];
        for (i, (name, intro, outro)) in cases.iter().copied().enumerate() {
            let mut pcm = episode(100 + i as u32, intro, outro);
            if name == "silence.mkv" {
                pcm.fill(0);
            }
            if name == "quiet-noisy.mkv" {
                let mut noise = 9_u32;
                for x in &mut pcm {
                    noise = noise.wrapping_mul(1664525).wrapping_add(1013904223);
                    *x = *x / 3 + (noise >> 24) as i16 - 128;
                }
            }
            encode(
                &targets.join(name),
                &pcm,
                if name.ends_with(".mp4") {
                    "aac"
                } else {
                    "flac"
                },
                rate,
            )?;
        }

        let output = Command::new(env!("CARGO_BIN_EXE_anatro-rs"))
            .env("XDG_CONFIG_HOME", root)
            .env("HOME", root)
            .env("APPDATA", root)
            .env("RUST_LOG", "anatro_rs=warn")
            .args(["scan", "--target"])
            .arg(&targets)
            .arg("--sample-reference")
            .arg(reference)
            .args([
                "--sample-intro",
                "4",
                "--sample-outro",
                "76",
                "--track",
                "0",
                "--json",
            ])
            .output()?;
        // The scanner can return null timings on per-file errors. Reject those
        // warnings so that a decoding failure never passes as a negative case.
        ensure!(
            output.status.success() && output.stderr.is_empty(),
            "scan failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let report: serde_json::Value = serde_json::from_slice(&output.stdout)?;
        let files = report["files"].as_array().context("missing files")?;
        assert_eq!(files.len(), cases.len());
        let mut failures = Vec::new();
        for (name, intro, outro) in cases {
            let file = files
                .iter()
                .find(|f| f["filename"] == name)
                .with_context(|| format!("missing {name}"))?;
            // Lossless matches should resolve to one PCM sample. Allow two
            // AAC frames at 44.1 kHz (about 46 ms) for encoder priming and seeking.
            let tolerance = if name.ends_with(".mp4") {
                0.050
            } else {
                1.0 / RATE as f64
            };
            for (field, position) in [("intro_start", intro), ("outro_start", outro)] {
                let actual = file.get(field).context("missing timing field")?;
                let expected = position.map(|n| n as f64 / RATE as f64);
                let ok = match expected {
                    Some(t) => actual.as_f64().is_some_and(|v| (v - t).abs() <= tolerance),
                    None => actual.is_null(),
                };
                let line = match (expected, actual.as_f64()) {
                    (Some(t), Some(v)) => format!(
                        "{name} {field}: {v:.6} s, error {:+.3} ms",
                        (v - t) * 1000.0
                    ),
                    _ => format!("{name} {field}: expected {expected:?}, got {actual}"),
                };
                println!("{line}");
                if !ok {
                    failures.push(line);
                }
            }
        }
        ensure!(failures.is_empty(), "{}", failures.join("\n"));
        Ok(())
    }
}
