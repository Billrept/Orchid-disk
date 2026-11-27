use std::{env, ffi::OsStr, path::Path, process::ExitCode, time::Instant};

use orbit_core::ScanResult;

const USAGE: &str = "Usage: orbit-cli [--help | --version | [--disk-usage] <scan-root>]\n\
                     Scans one folder and prints logical-compat accounting as one JSON object:\n\
                     complete, directories, logical_bytes, policy_skips, regular_files, scan_ns, unreadable.\n\
                     --disk-usage also reports allocated_bytes (st_blocks x 512, hard links counted once).\n\
                     Exit status: 0 scanned (complete or not), 1 scan failed, 2 usage error.";

fn main() -> ExitCode {
    let args: Vec<_> = env::args_os().skip(1).collect();
    match args.as_slice() {
        [flag] if flag == OsStr::new("--help") || flag == OsStr::new("-h") => {
            println!("{USAGE}");
            ExitCode::SUCCESS
        }
        [flag] if flag == OsStr::new("--version") || flag == OsStr::new("-V") => {
            println!("orbit-cli {}", orbit_core::VERSION);
            ExitCode::SUCCESS
        }
        [flag, root] if flag == OsStr::new("--disk-usage") => run(Path::new(root), true),
        [root] => run(Path::new(root), false),
        _ => {
            eprintln!("{USAGE}");
            ExitCode::from(2)
        }
    }
}

fn run(root: &Path, disk_usage: bool) -> ExitCode {
    let started = Instant::now();
    let outcome = orbit_core::scan_path(root);
    let elapsed = started.elapsed().as_nanos();
    match outcome {
        Ok(result) => {
            println!("{}", report_json(&result, elapsed, disk_usage));
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("Rust scan failed: {error}");
            ExitCode::from(1)
        }
    }
}

/// Keys are sorted, matching the Swift harness's `.sortedKeys` output.
/// `allocated_bytes` is emitted only on request so the default schema stays
/// exactly what `replay.py` and `bench.py` consume.
fn report_json(result: &ScanResult, scan_ns: u128, disk_usage: bool) -> String {
    let allocated = if disk_usage {
        format!("\"allocated_bytes\":{},", result.allocated_bytes())
    } else {
        String::new()
    };
    format!(
        "{{{allocated}\"complete\":{},\"directories\":{},\"logical_bytes\":{},\"policy_skips\":{},\"regular_files\":{},\"scan_ns\":{},\"unreadable\":{}}}",
        result.is_complete(),
        result.directory_count(),
        result.logical_bytes(),
        result.skipped().policy_skips(),
        result.file_count(),
        scan_ns,
        result.skipped().unreadable,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn json_has_exact_schema() {
        let dir = std::env::temp_dir().join(format!("orbit-cli-schema-{}", std::process::id()));
        std::fs::create_dir(&dir).expect("create scratch");
        std::fs::write(dir.join("a"), b"12345").expect("write file");
        let result = orbit_core::scan_path(&dir).expect("scan");
        let json = report_json(&result, 7, false);
        let with_disk = report_json(&result, 7, true);
        let allocated = result.allocated_bytes();
        std::fs::remove_dir_all(&dir).expect("cleanup");
        assert_eq!(
            json,
            "{\"complete\":true,\"directories\":1,\"logical_bytes\":5,\"policy_skips\":0,\"regular_files\":1,\"scan_ns\":7,\"unreadable\":0}"
        );
        assert_eq!(
            with_disk,
            format!(
                "{{\"allocated_bytes\":{allocated},\"complete\":true,\"directories\":1,\"logical_bytes\":5,\"policy_skips\":0,\"regular_files\":1,\"scan_ns\":7,\"unreadable\":0}}"
            )
        );
    }
}
