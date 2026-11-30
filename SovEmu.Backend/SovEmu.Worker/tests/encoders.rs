//! `sovemu-worker encoders` as the server runs it at startup: every encoder run for real and
//! timed, inside a budget.

use std::process::Command;
use std::time::{Duration, Instant};

use serde_json::Value;

fn run(budget_ms: u64) -> (Value, Duration) {
    run_with(budget_ms, &[])
}

/// With more of the encoders command's arguments.
fn run_with(budget_ms: u64, extra: &[&str]) -> (Value, Duration) {
    let started = Instant::now();
    let output = Command::new(env!("CARGO_BIN_EXE_sovemu-worker"))
        .args(["encoders", "--budget-ms", &budget_ms.to_string()])
        .args(extra)
        .output()
        .expect("run sovemu-worker");
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    let report = serde_json::from_slice(&output.stdout).expect("a JSON report, alone on stdout");
    (report, started.elapsed())
}

/// VP8 is timed as the server's settings run it, not at the encoder's own defaults.
#[test]
fn vp8_is_timed_with_the_sessions_speed_and_threads() {
    let (report, _) = run_with(10_000, &["--video-cpu-used=-4", "--video-threads=3"]);
    let vp8 = encoder(&report, "vp8");
    // What it ran with is the point, and that it opened and ran. A busy machine (CI, running
    // every test at once) may not finish even the smallest size in VP8's share, so running out
    // of time is allowed; any other error is not.
    assert_eq!(vp8["threads"], 3, "{report}");
    let timed = !vp8["timings"].as_array().unwrap().is_empty();
    let out_of_time = vp8["error"].as_str().is_some_and(|e| e.contains("ran out of time"));
    assert!(timed || out_of_time, "{report}");
}

/// The report's row for `codec` (both are libvpx's).
fn encoder<'a>(report: &'a Value, codec: &str) -> &'a Value {
    report["encoders"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["codec"] == codec)
        .unwrap_or_else(|| panic!("no {codec} in {report}"))
}

#[test]
fn every_encoder_is_run_as_a_session_runs_it_and_timed() {
    let (report, _) = run(10_000);
    // Within the budget, give or take a thread waking a little late.
    assert!(report["took_ms"].as_u64().unwrap() <= 10_250, "{report}");

    // VP8 and VP9, both libvpx's, on one thread (the session's default). H.264 was removed.
    let codecs: Vec<_> =
        report["encoders"].as_array().unwrap().iter().map(|e| &e["codec"]).collect();
    assert_eq!(codecs, ["vp8", "vp9"], "{report}");
    for (codec, threads) in [("vp8", 1), ("vp9", 1)] {
        let e = encoder(&report, codec);
        assert_eq!(
            (&e["encoder"], &e["hardware"], &e["threads"]),
            (&"libvpx".into(), &false.into(), &threads.into())
        );
        // A busy machine may not finish every size in its share: it works at the sizes it
        // finished, smallest first, and names the one it ran out of time at.
        if e["works"] == true {
            let sizes: Vec<_> = e["timings"]
                .as_array()
                .unwrap()
                .iter()
                .map(|t| (t["width"].as_u64().unwrap(), t["height"].as_u64().unwrap()))
                .collect();
            let all = [(256, 224), (640, 448), (1280, 720)];
            assert!(!sizes.is_empty() && all.starts_with(&sizes), "{e}");
            match all.get(sizes.len()) {
                None => assert!(e["too_slow_at"].is_null() && e["error"].is_null(), "{e}"),
                Some(&(w, h)) => {
                    assert_eq!(e["too_slow_at"], serde_json::json!([w, h]), "{e}");
                    assert!(e["error"].as_str().unwrap().starts_with("too slow at"), "{e}");
                }
            }
            for t in e["timings"].as_array().unwrap() {
                assert_eq!(t["frames"], 60);
                let (mean, p95) = (t["mean_ms"].as_f64().unwrap(), t["p95_ms"].as_f64().unwrap());
                assert!(mean > 0.0 && p95 >= mean * 0.5, "{t}");
            }
        } else {
            assert!(e["error"].as_str().unwrap().contains("ran out of time"), "{e}");
        }
    }
    for e in report["encoders"].as_array().unwrap() {
        // An error says why it does not work, or which size a working one was too slow at.
        assert_eq!(e["works"] == true, e["error"].is_null() || !e["too_slow_at"].is_null(), "{e}");
        if e["hardware"] == true {
            assert!(e["threads"].is_null(), "{e}");
        }
    }
}

#[test]
fn an_encoder_out_of_time_is_reported_as_not_working() {
    // No time at all: nothing can finish, and the report still comes at once.
    let (report, took) = run(0);
    assert!(took < Duration::from_secs(8), "the report waited {took:?}");
    for e in report["encoders"].as_array().unwrap() {
        assert_eq!(e["works"], false, "{e}");
        assert!(e["error"].is_string(), "{e}");
    }
    for codec in ["vp8", "vp9"] {
        assert_eq!(encoder(&report, codec)["error"], "ran out of time: too slow to be of use");
    }
}
