//! Build maximum-throughput PGO + fat-LTO + native-CPU binaries for TAS search.
//!
//! Usage:
//!   cargo run --offline -p ballance-search --bin build_pgo [-- extra cargo flags]

use std::{
    env,
    ffi::OsString,
    fs,
    io::{self, BufRead, BufReader, Write},
    path::{Path, PathBuf},
    process::{Command, ExitCode, Stdio},
};

const TRAINING_TAS: &str = "fixtures/tas/HS01_6f53e941c213.tas";
const TRAINING_CHECKPOINT: &str = "4390";
const TRAINING_LIMIT: usize = 23_250;

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("[pgo] error: {err}");
            ExitCode::FAILURE
        }
    }
}

fn run() -> Result<(), String> {
    let extra_args: Vec<String> = env::args().skip(1).collect();
    if extra_args.iter().any(|a| a == "-h" || a == "--help") {
        println!(
            "Usage: cargo run --offline -p ballance-search --bin build_pgo [-- <extra cargo flags>]\n\
             \n\
             Builds PGO + fat-LTO + target-cpu=native binaries (`branch_probe` and `search_replay`)\n\
             under `target/perf/`. Respects `PGO_DIR` (default: `target/pgo-data`)."
        );
        return Ok(());
    }

    let root = workspace_root()?;
    let pgo_dir = env::var_os("PGO_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| root.join("target/pgo-data"));
    let profdata = pgo_dir.join("merged.profdata");
    let llvm_profdata = find_llvm_profdata()?;
    println!("[pgo] using llvm-profdata: {}", llvm_profdata.display());

    if pgo_dir.exists() {
        fs::remove_dir_all(&pgo_dir)
            .map_err(|e| format!("failed to clear {}: {e}", pgo_dir.display()))?;
    }
    fs::create_dir_all(&pgo_dir)
        .map_err(|e| format!("failed to create {}: {e}", pgo_dir.display()))?;

    println!("[pgo] step 1/3: building instrumented perf binaries...");
    cargo_build_perf(
        &root,
        &[
            "-C".into(),
            "target-cpu=native".into(),
            "-C".into(),
            concat_flag("profile-generate=", &pgo_dir),
        ],
        &extra_args,
    )?;

    println!("[pgo] step 2/3: collecting HS01 training profiles...");
    collect_training_profiles(&root)?;
    merge_profraw(&llvm_profdata, &pgo_dir, &profdata)?;

    println!("[pgo] step 3/3: rebuilding PGO-optimized perf binaries...");
    cargo_build_perf(
        &root,
        &[
            "-C".into(),
            "target-cpu=native".into(),
            "-C".into(),
            concat_flag("profile-use=", &profdata),
        ],
        &extra_args,
    )?;

    let perf_dir = root.join("target/perf");
    println!("[pgo] done! Binaries at:");
    println!("  {}", exe_path(&perf_dir, "branch_probe").display());
    println!("  {}", exe_path(&perf_dir, "search_replay").display());
    Ok(())
}

fn workspace_root() -> Result<PathBuf, String> {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .map(Path::to_path_buf)
        .ok_or_else(|| "could not resolve workspace root from CARGO_MANIFEST_DIR".into())
}

fn exe_path(dir: &Path, stem: &str) -> PathBuf {
    dir.join(format!("{stem}{}", env::consts::EXE_SUFFIX))
}

fn concat_flag(prefix: &str, path: &Path) -> OsString {
    let mut flag = OsString::from(prefix);
    flag.push(path.as_os_str());
    flag
}

fn encode_rustflags(flags: &[OsString]) -> OsString {
    let mut out = OsString::new();
    for (i, flag) in flags.iter().enumerate() {
        if i > 0 {
            out.push("\x1f");
        }
        out.push(flag);
    }
    out
}

fn cargo_build_perf(root: &Path, rustflags: &[OsString], extra_args: &[String]) -> Result<(), String> {
    let cargo = env::var_os("CARGO").unwrap_or_else(|| OsString::from("cargo"));
    let status = Command::new(&cargo)
        .current_dir(root)
        .env_remove("RUSTFLAGS")
        .env("CARGO_ENCODED_RUSTFLAGS", encode_rustflags(rustflags))
        .args([
            "build",
            "--offline",
            "--profile",
            "perf",
            "-p",
            "ballance-search",
            "--bin",
            "branch_probe",
            "--bin",
            "search_replay",
        ])
        .args(extra_args)
        .status()
        .map_err(|e| format!("failed to run cargo: {e}"))?;
    if !status.success() {
        return Err(format!("cargo build failed with status {status}"));
    }
    Ok(())
}

fn collect_training_profiles(root: &Path) -> Result<(), String> {
    let perf_dir = root.join("target/perf");

    // 1. Persistent search_replay rules (exercises cold level load + full run)
    let search_replay = exe_path(&perf_dir, "search_replay");
    let mut child = Command::new(&search_replay)
        .current_dir(root)
        .arg("rules")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .map_err(|e| format!("failed to spawn {}: {e}", search_replay.display()))?;
    {
        let mut stdin = child.stdin.take().ok_or("missing search_replay stdin")?;
        let mut stdout = BufReader::new(child.stdout.take().ok_or("missing search_replay stdout")?);
        let req = serde_json::json!({ "movie": TRAINING_TAS }).to_string();
        let mut line = String::new();
        for _ in 0..2 {
            writeln!(stdin, "{req}").map_err(|e| format!("search_replay write failed: {e}"))?;
            stdin.flush().map_err(|e| format!("search_replay flush failed: {e}"))?;
            line.clear();
            let n = stdout
                .read_line(&mut line)
                .map_err(|e| format!("search_replay read failed: {e}"))?;
            if n == 0 {
                return Err("search_replay closed stdout unexpectedly".into());
            }
        }
    }
    let status = child
        .wait()
        .map_err(|e| format!("failed waiting for search_replay: {e}"))?;
    if !status.success() {
        return Err(format!("search_replay exited with status {status}"));
    }

    // 2. branch_probe (exercises checkpoint capture, restore_checkpoint, SearchTracker, Rayon)
    let branch_probe = exe_path(&perf_dir, "branch_probe");
    let mut child = Command::new(&branch_probe)
        .current_dir(root)
        .args([TRAINING_TAS, TRAINING_CHECKPOINT, "--threads", "4"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .map_err(|e| format!("failed to spawn {}: {e}", branch_probe.display()))?;
    {
        let mut stdin = child.stdin.take().ok_or("missing branch_probe stdin")?;
        let mut stdout = BufReader::new(child.stdout.take().ok_or("missing branch_probe stdout")?);
        let mut line = String::new();
        stdout
            .read_line(&mut line)
            .map_err(|e| format!("branch_probe READY read failed: {e}"))?;
        if line.trim() != "READY" {
            return Err(format!("expected READY from branch_probe, got {:?}", line.trim()));
        }
        let batch: Vec<_> = (0..8)
            .map(|_| serde_json::json!({ "ranges": [], "limit": TRAINING_LIMIT }))
            .collect();
        let req = serde_json::to_string(&batch).map_err(|e| e.to_string())?;
        writeln!(stdin, "{req}").map_err(|e| format!("branch_probe write failed: {e}"))?;
        stdin.flush().map_err(|e| format!("branch_probe flush failed: {e}"))?;
        for _ in 0..8 {
            line.clear();
            let n = stdout
                .read_line(&mut line)
                .map_err(|e| format!("branch_probe read failed: {e}"))?;
            if n == 0 {
                return Err("branch_probe closed stdout unexpectedly".into());
            }
        }
    }
    let status = child
        .wait()
        .map_err(|e| format!("failed waiting for branch_probe: {e}"))?;
    if !status.success() {
        return Err(format!("branch_probe exited with status {status}"));
    }

    Ok(())
}

fn merge_profraw(llvm_profdata: &Path, pgo_dir: &Path, profdata: &Path) -> Result<(), String> {
    let mut profraws = Vec::new();
    for entry in fs::read_dir(pgo_dir)
        .map_err(|e| format!("failed to list {}: {e}", pgo_dir.display()))?
    {
        let path = entry.map_err(|e| e.to_string())?.path();
        if path.extension().and_then(|s| s.to_str()) == Some("profraw") {
            profraws.push(path);
        }
    }
    profraws.sort();
    if profraws.is_empty() {
        return Err(format!("no .profraw files produced in {}", pgo_dir.display()));
    }
    let status = Command::new(llvm_profdata)
        .arg("merge")
        .arg("-o")
        .arg(profdata)
        .args(&profraws)
        .status()
        .map_err(|e| format!("failed to run {}: {e}", llvm_profdata.display()))?;
    if !status.success() {
        return Err(format!("llvm-profdata merge failed with status {status}"));
    }
    Ok(())
}

fn find_llvm_profdata() -> Result<PathBuf, String> {
    let target_name = format!("llvm-profdata{}", env::consts::EXE_SUFFIX);

    let rustc = env::var_os("RUSTC").unwrap_or_else(|| OsString::from("rustc"));
    if let Ok(output) = Command::new(&rustc).args(["--print", "sysroot"]).output()
        && output.status.success()
    {
        let sysroot = PathBuf::from(String::from_utf8_lossy(&output.stdout).trim());
        if let Some(found) = find_file_recursive(&sysroot, &target_name) {
            return Ok(found);
        }
    }

    if let Some(path_var) = env::var_os("PATH") {
        for dir in env::split_paths(&path_var) {
            let candidate = dir.join(&target_name);
            if candidate.is_file() {
                return Ok(candidate);
            }
        }
    }

    #[cfg(target_os = "macos")]
    if let Ok(output) = Command::new("xcrun").args(["--find", "llvm-profdata"]).output()
        && output.status.success()
    {
        let candidate = PathBuf::from(String::from_utf8_lossy(&output.stdout).trim());
        if candidate.is_file() {
            return Ok(candidate);
        }
    }

    Err("llvm-profdata not found (install rustup component llvm-tools)".into())
}

fn find_file_recursive(root: &Path, name: &str) -> Option<PathBuf> {
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let entries = match fs::read_dir(&dir) {
            Ok(e) => e,
            Err(e) if e.kind() == io::ErrorKind::PermissionDenied => continue,
            Err(_) => continue,
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if entry.file_name().to_str() == Some(name) && path.is_file() {
                return Some(path);
            }
            if entry.file_type().is_ok_and(|t| t.is_dir()) {
                stack.push(path);
            }
        }
    }
    None
}
