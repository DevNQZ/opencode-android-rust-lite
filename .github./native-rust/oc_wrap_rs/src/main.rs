use std::env;
use std::ffi::{CString, OsStr};
use std::fs::{self, File};
use std::io::{BufRead, BufReader};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::thread;
use std::time::Duration;

const FALLBACK_HOME: &str = "/data/user/0/com.zarmanah.opencode/files/server-home";

#[derive(Debug)]
struct DispatchEntry {
    kind: char,
    target: String,
    extra: String,
}

fn file_readable(path: &Path) -> bool {
    fs::metadata(path).map(|m| m.is_file()).unwrap_or(false)
}

fn resolve_native_dir() -> Option<PathBuf> {
    if let Ok(exe) = fs::read_link("/proc/self/exe") {
        if let Some(parent) = exe.parent() {
            return Some(parent.to_path_buf());
        }
    }
    env::var_os("OC_NATIVE_DIR")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
}

fn resolve_home(inv: &str) -> PathBuf {
    const NEEDLE: &str = "/files/server-home";
    if let Some(idx) = inv.find(NEEDLE) {
        return PathBuf::from(&inv[..idx + NEEDLE.len()]);
    }
    if let Some(home) = env::var_os("HOME").filter(|v| !v.is_empty()) {
        let p = PathBuf::from(&home);
        if file_readable(&p.join(".oc-dispatch.tab")) {
            return p;
        }
    }
    PathBuf::from(FALLBACK_HOME)
}

fn lookup_dispatch(tab_path: &Path, rel: &str, base: &str) -> Option<DispatchEntry> {
    let file = File::open(tab_path).ok()?;
    let reader = BufReader::new(file);
    let mut fallback: Option<DispatchEntry> = None;

    for line in reader.lines().map_while(Result::ok) {
        let trimmed = line.trim_end_matches(&['\r', '\n'][..]);
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let mut parts = trimmed.split('\t');
        let key = match parts.next() {
            Some(k) => k,
            None => continue,
        };
        let kind_str = match parts.next() {
            Some(k) if !k.is_empty() => k,
            _ => continue,
        };
        let target = match parts.next() {
            Some(t) => t,
            None => continue,
        };
        let extra = parts.next().unwrap_or("");
        let kind = kind_str.chars().next().unwrap_or('\0');

        if !rel.is_empty() && key == rel {
            return Some(DispatchEntry {
                kind,
                target: target.to_string(),
                extra: extra.to_string(),
            });
        }
        if fallback.is_none() && !base.is_empty() && key == base {
            fallback = Some(DispatchEntry {
                kind,
                target: target.to_string(),
                extra: extra.to_string(),
            });
        }
    }
    fallback
}

fn basename(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

fn main() {
    let native_dir = match resolve_native_dir() {
        Some(d) => d,
        None => {
            eprintln!("oc_wrap_rs: unable to resolve nativeLibraryDir");
            std::process::exit(127);
        }
    };

    let raw_args: Vec<String> = env::args().collect();
    let inv = raw_args.first().map(|s| s.as_str()).unwrap_or("");
    let base = basename(inv);
    let rest_args = if raw_args.len() > 1 {
        &raw_args[1..]
    } else {
        &[]
    };

    let home = resolve_home(inv);
    let files_dir = home.parent().unwrap_or(Path::new("/")).to_path_buf();
    let home_str = home.to_string_lossy();
    let rel = inv
        .strip_prefix(home_str.as_ref())
        .and_then(|s| s.strip_prefix('/'))
        .unwrap_or("");

    let tab_path = home.join(".oc-dispatch.tab");
    let entry = match lookup_dispatch(&tab_path, rel, base) {
        Some(e) => e,
        None => {
            eprintln!("oc_wrap_rs: unknown tool '{base}' ({rel})");
            std::process::exit(127);
        }
    };

    env::set_var("HOME", &home);
    env::remove_var("LD_PRELOAD");
    env::remove_var("OC_PROC_EXE");
    env::remove_var("OC_JAVA_HOME");

    let tc_usr = home.join("toolchain/usr");
    let tc_lib = tc_usr.join("lib");
    let java_home = tc_lib.join("jvm/java-21-openjdk");

    match entry.kind {
        'S' => {
            env::remove_var("LD_LIBRARY_PATH");
            let script_path = if entry.target.starts_with('/') {
                PathBuf::from(&entry.target)
            } else {
                home.join(&entry.target)
            };
            let err = Command::new("/system/bin/sh")
                .arg(&script_path)
                .args(rest_args)
                .exec();
            eprintln!("oc_wrap_rs: exec /system/bin/sh failed: {err}");
            std::process::exit(127);
        }
        'M' => {
            env::remove_var("LD_LIBRARY_PATH");
            let server_dir = files_dir.join("server");
            let musl_bin = native_dir.join("liboc_musl.so");
            let opencode_bin = native_dir.join(&entry.target);
            let err = Command::new(&musl_bin)
                .arg("--library-path")
                .arg(&server_dir)
                .arg(&opencode_bin)
                .args(rest_args)
                .exec();
            eprintln!("oc_wrap_rs: exec musl failed: {err}");
            std::process::exit(127);
        }
        'J' => {
            let mod_path = java_home.join("lib/modules");
            let jvm_path = java_home.join("lib/server/libjvm.so");
            let tc_marker = home.join(".toolchain-version");
            // Wait up to 30s with backoff if toolchain is still unpacking
            for _ in 0..150 {
                if file_readable(&mod_path) && file_readable(&jvm_path) && file_readable(&tc_marker)
                {
                    break;
                }
                thread::sleep(Duration::from_millis(200));
            }
            let tool = if entry.extra.is_empty() {
                base
            } else {
                entry.extra.as_str()
            };
            env::set_var("JAVA_HOME", &java_home);
            env::set_var("OC_JAVA_HOME", &java_home);
            env::set_var("OC_PROC_EXE", java_home.join("bin").join(tool));
            let ld_path = format!(
                "{}/lib/server:{}/lib:{}/../lib:{}:{}",
                java_home.display(),
                java_home.display(),
                java_home.display(),
                tc_lib.display(),
                native_dir.display()
            );
            env::set_var("LD_LIBRARY_PATH", ld_path);
            env::set_var("LD_PRELOAD", native_dir.join("liboc_preload.so"));

            let elf_path = native_dir.join(&entry.target);
            let err = Command::new(&elf_path)
                .arg0(OsStr::from_bytes(inv.as_bytes()))
                .args(rest_args)
                .exec();
            eprintln!("oc_wrap_rs: exec jvm tool failed: {err}");
            std::process::exit(127);
        }
        _ => {
            match entry.extra.as_str() {
                "adb" => {
                    let and_home = home.join(".android");
                    let tmp_dir = home.join("tmp");
                    let _ = fs::create_dir_all(&and_home);
                    let _ = fs::create_dir_all(&tmp_dir);
                    env::set_var("ANDROID_USER_HOME", &and_home);
                    env::set_var("TMPDIR", &tmp_dir);
                    if env::var_os("ANDROID_ADB_SERVER_PORT").is_none() {
                        env::set_var("ANDROID_ADB_SERVER_PORT", "15037");
                    }
                    env::set_var("LD_LIBRARY_PATH", tc_lib.join("adb-libs"));
                }
                "git" => {
                    env::set_var("LD_LIBRARY_PATH", &tc_lib);
                    env::set_var("GIT_EXEC_PATH", tc_usr.join("libexec/git-core"));
                    let tls1 = tc_usr.join("etc/tls/cert.pem");
                    let tls2 = files_dir.join("server/ca-certificates.crt");
                    let chosen = if file_readable(&tls1) {
                        Some(tls1)
                    } else if file_readable(&tls2) {
                        Some(tls2)
                    } else {
                        None
                    };
                    if let Some(ca) = chosen {
                        if env::var_os("SSL_CERT_FILE").is_none() {
                            env::set_var("SSL_CERT_FILE", &ca);
                        }
                        if env::var_os("GIT_SSL_CAINFO").is_none() {
                            env::set_var("GIT_SSL_CAINFO", &ca);
                        }
                    }
                }
                "uclib" => {
                    env::set_var("LD_LIBRARY_PATH", &tc_lib);
                }
                _ => {
                    env::remove_var("LD_LIBRARY_PATH");
                }
            }

            let elf_path = native_dir.join(&entry.target);
            // Keep argv[0] intact for multicall binaries
            let _ = CString::new(inv);
            let err = Command::new(&elf_path)
                .arg0(OsStr::from_bytes(inv.as_bytes()))
                .args(rest_args)
                .exec();
            eprintln!("oc_wrap_rs: exec {} failed: {err}", elf_path.display());
            std::process::exit(127);
        }
    }
}
