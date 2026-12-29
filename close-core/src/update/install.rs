use super::*;

/// Take the install lock, refusing a live one. A lock file older than
/// [`INSTALL_LOCK_STALE_SECS`] is a crash leftover and is replaced.
pub fn acquire_install_lock(paths: &UpdatePaths, now: u64) -> Result<InstallLock> {
    use std::io::Write;
    paths.ensure()?;
    let path = paths.install_lock();
    if let Ok(meta) = std::fs::metadata(&path) {
        let age = meta
            .modified()
            .ok()
            .and_then(|m| m.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|d| now.saturating_sub(d.as_secs()))
            .unwrap_or(u64::MAX);
        if age < INSTALL_LOCK_STALE_SECS {
            return Err(UpdateError::Other(
                "another update install is already in progress".into(),
            ));
        }
        let _ = std::fs::remove_file(&path);
    }
    let mut f = std::fs::OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(true)
        .open(&path)?;
    writeln!(f, "{} {now}", std::process::id())?;
    Ok(InstallLock { path })
}

pub(super) fn probe_name() -> String {
    format!(".close-update-probe-{}", std::process::id())
}

/// Can we create a file next to `dir`? The helper re-checks this right before
/// the swap; doing it here as well turns "read-only volume" into an actionable
/// message instead of a half-finished install.
pub fn probe_writable(dir: &Path) -> Result<()> {
    let probe = dir.join(probe_name());
    let mut f = std::fs::File::create(&probe)
        .map_err(|e| UpdateError::NotWritable(format!("{}: {e}", dir.display())))?;
    use std::io::Write;
    let written = f.write_all(b"probe").and_then(|_| f.sync_all());
    drop(f);
    let _ = std::fs::remove_file(&probe);
    written.map_err(|e| UpdateError::NotWritable(format!("{}: {e}", dir.display())))
}

/// Identity of the volume that holds `path`. `None` = "cannot tell", which the
/// callers treat as the same volume (the atomic-rename check then rests on the
/// paths being siblings, which [`staging_root`] guarantees).
#[cfg(unix)]
pub(super) fn volume_id(path: &Path) -> Option<u64> {
    use std::os::unix::fs::MetadataExt;
    std::fs::metadata(path).ok().map(|m| m.dev())
}

#[cfg(windows)]
pub(super) fn volume_id(path: &Path) -> Option<u64> {
    // No statfs in std; the drive root is the volume for every Windows path we
    // care about (a mounted folder on another drive would need a reparse point).
    let s = path.to_string_lossy();
    let bytes = s.as_bytes();
    if bytes.len() >= 2 && bytes[1] == b':' {
        return Some(bytes[0].to_ascii_uppercase() as u64);
    }
    None
}

#[cfg(all(not(unix), not(windows)))]
pub(super) fn volume_id(_path: &Path) -> Option<u64> {
    None
}

/// True when both paths are on one volume (so `rename` is atomic).
pub fn same_volume(a: &Path, b: &Path) -> bool {
    match (volume_id(a), volume_id(b)) {
        (Some(x), Some(y)) => x == y,
        _ => true,
    }
}

/// Where a package is unpacked: a hidden SIBLING of the install root, so the
/// final `rename` into place stays inside one volume.
pub fn staging_root(install_root: &Path) -> PathBuf {
    let parent = install_root.parent().unwrap_or_else(|| Path::new("."));
    parent.join(".close-update-staging")
}

/// Create (or reuse) the staging directory and prove it is on the install
/// volume. Returns `CrossVolume` rather than copying across a mount point.
pub fn ensure_staging(install_root: &Path) -> Result<PathBuf> {
    let root = staging_root(install_root);
    std::fs::create_dir_all(&root)?;
    let base = install_root.parent().unwrap_or(install_root);
    if !same_volume(base, &root) {
        return Err(UpdateError::CrossVolume);
    }
    Ok(root)
}

pub(super) fn rd16(b: &[u8], o: usize) -> Option<u16> {
    Some(u16::from_le_bytes([*b.get(o)?, *b.get(o + 1)?]))
}

pub(super) fn rd32(b: &[u8], o: usize) -> Option<u32> {
    Some(u32::from_le_bytes([
        *b.get(o)?,
        *b.get(o + 1)?,
        *b.get(o + 2)?,
        *b.get(o + 3)?,
    ]))
}

pub(super) fn zip_entries(bytes: &[u8]) -> Result<Vec<ZipEntry>> {
    // End-of-central-directory: search backwards (a trailing comment may follow).
    let min = bytes.len().saturating_sub(66_000);
    let mut eocd = None;
    if bytes.len() >= 22 {
        let mut i = bytes.len() - 22;
        loop {
            if rd32(bytes, i) == Some(0x0605_4b50) {
                eocd = Some(i);
                break;
            }
            if i == min {
                break;
            }
            i -= 1;
        }
    }
    let eocd = eocd.ok_or_else(|| UpdateError::Zip("no end-of-central-directory record".into()))?;
    let count = rd16(bytes, eocd + 10).unwrap_or(0) as usize;
    let cd_off = rd32(bytes, eocd + 16).unwrap_or(0) as usize;
    if count > MAX_ENTRIES {
        return Err(UpdateError::Zip(format!(
            "{count} entries is over the {MAX_ENTRIES} limit"
        )));
    }
    let mut out = Vec::with_capacity(count.min(4096));
    let mut p = cd_off;
    for _ in 0..count {
        if rd32(bytes, p) != Some(0x0201_4b50) {
            return Err(UpdateError::Zip(format!(
                "bad central-directory record at {p}"
            )));
        }
        let made_by = rd16(bytes, p + 4).unwrap_or(0);
        let method = rd16(bytes, p + 10).unwrap_or(0);
        let comp_size = rd32(bytes, p + 20).unwrap_or(0) as u64;
        let uncomp_size = rd32(bytes, p + 24).unwrap_or(0) as u64;
        let fnlen = rd16(bytes, p + 28).unwrap_or(0) as usize;
        let extralen = rd16(bytes, p + 30).unwrap_or(0) as usize;
        let commentlen = rd16(bytes, p + 32).unwrap_or(0) as usize;
        let ext_attr = rd32(bytes, p + 38).unwrap_or(0);
        let local_off = rd32(bytes, p + 42).unwrap_or(0) as u64;
        let name_start = p + 46;
        let name_end = name_start + fnlen;
        if name_end > bytes.len() {
            return Err(UpdateError::Zip("truncated entry name".into()));
        }
        let name = String::from_utf8_lossy(&bytes[name_start..name_end]).into_owned();
        // The unix mode lives in the high half of the external attributes and
        // only exists when the archive was made on unix.
        let mode = if made_by >> 8 == 3 { ext_attr >> 16 } else { 0 };
        out.push(ZipEntry {
            name,
            method,
            comp_size,
            uncomp_size,
            local_off,
            mode,
        });
        p = name_end + extralen + commentlen;
    }
    Ok(out)
}

/// Resolve one archive name under `dest`, refusing everything that could escape.
/// This is the zip-slip gate: drawn as a function so the test can hit it
/// directly with `../`, an absolute path and a Windows drive letter.
pub fn safe_entry_path(dest: &Path, name: &str) -> Result<PathBuf> {
    if name.is_empty() {
        return Err(UpdateError::Zip("empty entry name".into()));
    }
    // A backslash is a separator on Windows even inside a "unix" zip.
    let normalized = name.replace('\\', "/");
    if normalized.starts_with('/') {
        return Err(UpdateError::Zip(format!(
            "absolute path in archive: {name}"
        )));
    }
    let bytes = normalized.as_bytes();
    if bytes.len() >= 2 && bytes[1] == b':' && bytes[0].is_ascii_alphabetic() {
        return Err(UpdateError::Zip(format!(
            "drive-letter path in archive: {name}"
        )));
    }
    let mut out = dest.to_path_buf();
    let mut depth = 0usize;
    for part in normalized.split('/') {
        match part {
            "" | "." => continue,
            ".." => {
                return Err(UpdateError::Zip(format!(
                    "parent-directory escape in archive: {name}"
                )))
            }
            p => {
                if p.contains('\0') {
                    return Err(UpdateError::Zip(format!(
                        "NUL byte in archive name: {name}"
                    )));
                }
                out.push(p);
                depth += 1;
            }
        }
    }
    if depth == 0 {
        return Err(UpdateError::Zip(format!(
            "entry resolves to the destination itself: {name}"
        )));
    }
    Ok(out)
}

pub(super) fn inflate(raw: &[u8], expected: u64) -> Result<Vec<u8>> {
    use flate2::read::DeflateDecoder;
    let mut out = Vec::new();
    let cap = expected.min(MAX_ENTRY_BYTES) as usize;
    out.reserve(cap.min(1 << 20));
    let mut dec = DeflateDecoder::new(raw).take(MAX_ENTRY_BYTES + 1);
    dec.read_to_end(&mut out)
        .map_err(|e| UpdateError::Zip(format!("inflate failed: {e}")))?;
    if out.len() as u64 > MAX_ENTRY_BYTES {
        return Err(UpdateError::Zip("entry expands past the size limit".into()));
    }
    Ok(out)
}

/// Set a POSIX mode (unix only). Split out because it is the one platform API
/// in the extractor; the non-unix twin is a no-op, so the package stays neutral.
#[cfg(unix)]
pub(super) fn apply_mode(path: &Path, mode: u32) {
    use std::os::unix::fs::PermissionsExt;
    if mode & 0o777 == 0 {
        return;
    }
    let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode & 0o777));
}

#[cfg(not(unix))]
pub(super) fn apply_mode(_path: &Path, _mode: u32) {}

/// Unpack a `.zip` into `dest`. Only regular files and directories survive:
/// symlinks, devices and FIFOs are refused by name, not silently skipped.
pub fn extract_zip(bytes: &[u8], dest: &Path) -> Result<Extracted> {
    let entries = zip_entries(bytes)?;
    std::fs::create_dir_all(dest)?;
    let mut out = Extracted::default();
    let mut total = 0u64;
    for e in entries {
        let is_dir = e.name.ends_with('/') || (e.mode & 0o170000) == 0o040000;
        // Unix file-type bits. 0o100000 regular, 0o040000 dir, 0o120000 symlink.
        match e.mode & 0o170000 {
            0 | 0o100000 | 0o040000 => {}
            0o120000 => {
                return Err(UpdateError::Zip(format!("symlink in archive: {}", e.name)));
            }
            other => {
                return Err(UpdateError::Zip(format!(
                    "special file (mode {:o}) in archive: {}",
                    other, e.name
                )))
            }
        }
        let path = safe_entry_path(dest, &e.name)?;
        if is_dir {
            std::fs::create_dir_all(&path)?;
            apply_mode(&path, e.mode);
            out.dirs.push(path);
            continue;
        }
        if e.uncomp_size > MAX_ENTRY_BYTES {
            return Err(UpdateError::Zip(format!(
                "{} is over the per-entry limit",
                e.name
            )));
        }
        let data = match e.method {
            0 => {
                if e.comp_size > MAX_ENTRY_BYTES {
                    return Err(UpdateError::Zip(format!(
                        "{} is over the per-entry limit",
                        e.name
                    )));
                }
                let start = e.local_off as usize;
                // Local header: 30 + name + extra, then the payload.
                if rd32(bytes, start) != Some(0x0403_4b50) {
                    return Err(UpdateError::Zip(format!("bad local header for {}", e.name)));
                }
                let fnlen = rd16(bytes, start + 26).unwrap_or(0) as usize;
                let extralen = rd16(bytes, start + 28).unwrap_or(0) as usize;
                let data_start = start + 30 + fnlen + extralen;
                let data_end = data_start + e.comp_size as usize;
                if data_end > bytes.len() {
                    return Err(UpdateError::Zip(format!("truncated entry {}", e.name)));
                }
                bytes[data_start..data_end].to_vec()
            }
            8 => {
                let start = e.local_off as usize;
                if rd32(bytes, start) != Some(0x0403_4b50) {
                    return Err(UpdateError::Zip(format!("bad local header for {}", e.name)));
                }
                let fnlen = rd16(bytes, start + 26).unwrap_or(0) as usize;
                let extralen = rd16(bytes, start + 28).unwrap_or(0) as usize;
                let data_start = start + 30 + fnlen + extralen;
                let data_end = data_start + e.comp_size as usize;
                if data_end > bytes.len() {
                    return Err(UpdateError::Zip(format!("truncated entry {}", e.name)));
                }
                inflate(&bytes[data_start..data_end], e.uncomp_size)?
            }
            m => {
                return Err(UpdateError::Zip(format!(
                    "compression method {m} is not supported"
                )))
            }
        };
        total += data.len() as u64;
        if total > MAX_TOTAL_BYTES {
            return Err(UpdateError::Zip(
                "archive expands past the total size limit".into(),
            ));
        }
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(&path, &data)?;
        apply_mode(&path, e.mode);
        out.files.push(path);
    }
    Ok(out)
}

/// The directory a staged package exposes. A `portable-zip` usually wraps its
/// content in one top-level folder; a `.app` zip carries exactly one bundle.
pub fn locate_staged(dest: &Path, kind: PackageKind) -> Result<PathBuf> {
    match kind {
        PackageKind::AppBundleZip => {
            let bundles: Vec<PathBuf> = std::fs::read_dir(dest)?
                .filter_map(|e| e.ok())
                .map(|e| e.path())
                .filter(|p| {
                    p.file_name()
                        .and_then(|n| n.to_str())
                        .map(|n| n.ends_with(".app"))
                        .unwrap_or(false)
                })
                .collect();
            match bundles.len() {
                1 => Ok(bundles
                    .into_iter()
                    .next()
                    .unwrap_or_else(|| dest.to_path_buf())),
                0 => Err(UpdateError::Zip(
                    "the archive contains no .app bundle".into(),
                )),
                n => Err(UpdateError::Zip(format!(
                    "the archive contains {n} .app bundles"
                ))),
            }
        }
        PackageKind::PortableZip => {
            let entries: Vec<PathBuf> = std::fs::read_dir(dest)?
                .filter_map(|e| e.ok())
                .map(|e| e.path())
                .collect();
            if entries.len() == 1 && entries[0].is_dir() {
                Ok(entries[0].clone())
            } else {
                Ok(dest.to_path_buf())
            }
        }
        // An AppImage is one file; the "staged tree" is the file itself.
        PackageKind::AppImage | PackageKind::Executable => Ok(dest.to_path_buf()),
    }
}

/// Quote for a POSIX shell (single quotes, embedded quote escaped).
pub fn sh_quote(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for c in s.chars() {
        match c {
            '"' | '$' | '`' | '\\' => {
                out.push('\\');
                out.push(c);
            }
            _ => out.push(c),
        }
    }
    out.push('"');
    out
}

/// Escape a path/value for a double-quoted `.cmd` script context.
///
/// v3.1.2 (P2-13): the Windows helper interpolated install/log/staged paths
/// raw into `set "LOG=..."`, so a path containing `%` was expanded by cmd and
/// a path containing `!` was eaten by delayed expansion. `%` is doubled; `!`
/// is caret-escaped as a second belt (the helper also no longer enables
/// delayed expansion).
pub fn cmd_quote(s: &str) -> String {
    s.replace('%', "%%").replace('!', "^!")
}

pub(super) fn posix_launch(plan: &InstallPlan) -> String {
    match plan.kind {
        PackageKind::AppBundleZip => format!(
            "launch() {{ open {} >> \"$LOG\" 2>&1 || log \"open failed\"; }}",
            sh_quote(&plan.install_root.to_string_lossy())
        ),
        PackageKind::PortableZip => {
            let exe = plan.install_root.join("Close Agent");
            format!(
                "launch() {{ {} >> \"$LOG\" 2>&1 & }}",
                sh_quote(&exe.to_string_lossy())
            )
        }
        PackageKind::AppImage => format!(
            "launch() {{ {} >> \"$LOG\" 2>&1 & }}",
            sh_quote(&plan.install_root.to_string_lossy())
        ),
        PackageKind::Executable => "launch() { :; }".to_string(),
    }
}

/// The POSIX helper (macOS and Linux). Steps, in order:
/// wait for the old pid -> probe writability -> back up -> move in -> fix
/// permissions -> launch -> wait for the boot marker -> roll back on timeout.
pub fn script_sh(plan: &InstallPlan) -> String {
    let install = sh_quote(&plan.install_root.to_string_lossy());
    let staged = sh_quote(&plan.staged.to_string_lossy());
    let backup = sh_quote(&plan.backup().to_string_lossy());
    let stage = sh_quote(&plan.staging_root().to_string_lossy());
    let log = sh_quote(&plan.log.to_string_lossy());
    let boot = sh_quote(&plan.boot_marker.to_string_lossy());
    let failed = sh_quote(&plan.failed_marker.to_string_lossy());
    let parent = sh_quote(&plan.parent().to_string_lossy());
    let quarantine = if plan.kind == PackageKind::AppBundleZip {
        format!("xattr -dr com.apple.quarantine {install} >> \"$LOG\" 2>&1 || log \"xattr failed (not fatal)\"\n")
    } else {
        String::new()
    };
    let chmod = if matches!(plan.kind, PackageKind::AppImage | PackageKind::Executable) {
        format!("chmod +x {install} >> \"$LOG\" 2>&1 || log \"chmod failed\"\n")
    } else {
        String::new()
    };
    let finish = if plan.kind == PackageKind::Executable {
        "log \"executable replaced\"\nrm -rf \"$STAGE\" >> \"$LOG\" 2>&1\nexit 0\n"
    } else {
        ""
    };
    // AppImage is a file, the others are directories: one flag decides how to
    // remove the (failed) new install.
    let remove_new = if matches!(plan.kind, PackageKind::AppImage | PackageKind::Executable) {
        format!("rm -f {install}\n")
    } else {
        format!("rm -rf {install}\n")
    };
    let move_in = if matches!(plan.kind, PackageKind::AppImage | PackageKind::Executable) {
        format!("mv -f {staged} {install} >> \"$LOG\" 2>&1")
    } else {
        format!("mv {staged} {install} >> \"$LOG\" 2>&1")
    };
    format!(
        r#"#!/bin/sh
# Close Agent {version} update helper (generated, do not edit).
# The app has already downloaded, verified and unpacked the package.
set -u
LOG={log}
INSTALL={install}
STAGED={staged}
BACKUP={backup}
STAGE={stage}
BOOT={boot}
FAILED={failed}
PID={pid}
BOOT_TIMEOUT={boot_timeout}
mkdir -p "$(dirname "$LOG")" 2>/dev/null || true
log() {{ printf '[%s] %s\n' "$(date '+%Y-%m-%d %H:%M:%S')" "$*" >> "$LOG"; }}
{launch}
fail_update() {{
  code=$1; why=$2
  log "FAILED: $why (exit $code)"
  printf '%s %s\n' "$(date +%s)" "$why" >> "$FAILED" 2>/dev/null
  rm -f "$BOOT" 2>/dev/null
  # v3.0.6 (P2): removing the "new" install used to happen FIRST and
  # unconditionally. When the failure came before the swap (a read-only parent,
  # "cannot move the old install aside"), $INSTALL was still the WORKING old
  # version -- and this deleted it, with $BACKUP empty so nothing was restored.
  # Only clean up when the old install has actually been moved aside.
  if [ -e "$BACKUP" ]; then
    {remove_new}
    mv "$BACKUP" "$INSTALL" >> "$LOG" 2>&1 || log "RESTORE FAILED: the backup is at $BACKUP"
  else
    log "the old install was never moved aside; nothing to undo"
  fi
  # The downloaded archive and the unpacked copy are ours to clean up.
  rm -rf "$STAGE" >> "$LOG" 2>&1
  launch
  exit "$code"
}}
log "helper start: {old_version} -> {version} (pid $PID)"
i=0
while kill -0 "$PID" 2>/dev/null; do
  i=$((i+1))
  [ "$i" -ge 300 ] && log "old pid still alive after 300s; continuing"
  [ "$i" -ge 300 ] && break
  sleep 1
done
log "old process is gone"
PROBE={parent}/.close-update-probe.$$
( : > "$PROBE" ) 2>>"$LOG" || {{ log "writability probe failed: {parent} is read-only"; fail_update 7 writability; }}
rm -f "$PROBE" 2>/dev/null
log "writability probe ok"
mv "$INSTALL" "$BACKUP" >> "$LOG" 2>&1 || {{ log "cannot move the old install aside"; fail_update 8 backup; }}
{move_in} || {{ log "cannot move the new install into place"; fail_update 9 place; }}
{quarantine}{chmod}log "new build is in place"
{finish}
rm -f "$BOOT" 2>/dev/null
launch
i=0
while [ "$i" -lt "$BOOT_TIMEOUT" ]; do
  if [ -f "$BOOT" ]; then log "healthy: boot marker found"; rm -rf "$STAGE" >> "$LOG" 2>&1; exit 0; fi
  sleep 1
  i=$((i+1))
done
fail_update 10 boot-timeout
"#,
        version = plan.version,
        old_version = plan.old_version,
        log = log,
        install = install,
        staged = staged,
        backup = backup,
        stage = stage,
        boot = boot,
        failed = failed,
        pid = plan.pid,
        boot_timeout = plan.boot_timeout,
        launch = posix_launch(plan),
        remove_new = remove_new,
        move_in = move_in,
        quarantine = quarantine,
        chmod = chmod,
        finish = finish,
        parent = parent,
    )
}

/// The Windows helper. Same order, same failure numbers, same markers.
pub fn script_cmd(plan: &InstallPlan) -> String {
    // v3.1.2 (P2-13): every path inserted into the batch script goes through
    // cmd_quote so `%` / `!` in a user's install or data path cannot make cmd
    // expand it into a different path.
    let install_raw = plan.install_root.to_string_lossy().to_string();
    let install = cmd_quote(&install_raw);
    let staged = cmd_quote(&plan.staged.to_string_lossy());
    let backup = cmd_quote(&plan.backup().to_string_lossy());
    let log = cmd_quote(&plan.log.to_string_lossy());
    let boot = cmd_quote(&plan.boot_marker.to_string_lossy());
    let failed = cmd_quote(&plan.failed_marker.to_string_lossy());
    let parent = cmd_quote(&plan.parent().to_string_lossy());
    let stage = cmd_quote(&plan.staging_root().to_string_lossy());
    let relaunch = match plan.kind {
        PackageKind::AppImage | PackageKind::Executable => install.clone(),
        _ => cmd_quote(&format!("{install_raw}\\Close Agent.exe")),
    };
    let place = match plan.kind {
        PackageKind::Executable => format!("move /Y {staged} {install} >>\"%LOG%\" 2>&1"),
        _ => "xcopy \"%STAGED%\" \"%INSTALL%\\\" /E /I /H /Y /Q >>\"%LOG%\" 2>&1".to_string(),
    };
    let finish = if plan.kind == PackageKind::Executable {
        ">>\"%LOG%\" echo executable replaced\nrd /s /q \"%STAGE%\" >>\"%LOG%\" 2>&1\nexit /b 0\n"
    } else {
        ""
    };
    format!(
        r#"@echo off
rem Close Agent {version} update helper (generated, do not edit).
setlocal enableextensions
set "LOG={log}"
set "INSTALL={install}"
set "STAGED={staged}"
set "BACKUP={backup}"
set "BOOT={boot}"
set "FAILED={failed}"
set "PID={pid}"
set "PARENT={parent}"
set "STAGE={stage}"
set "APP={relaunch}"
set "NOW=0"
for /f "delims=" %%i in ('powershell -NoProfile -Command "Write-Output ([DateTimeOffset]::UtcNow.ToUnixTimeSeconds())" 2^>nul') do set "NOW=%%i"
if not exist "%LOG%" type nul > "%LOG%"
>>"%LOG%" echo helper start {old_version} ^-^> {version} pid %PID%
set /a WAIT=0
:waitloop
tasklist /FI "PID eq %PID%" /NH 2>nul | findstr /C:" %PID% " >nul
if errorlevel 1 goto waited
set /a WAIT+=1
if %WAIT% GEQ 300 goto waited
timeout /t 1 /nobreak >nul
goto waitloop
:waited
>>"%LOG%" echo old process is gone
set "PROBE=%PARENT%\.close-update-probe.tmp"
> "%PROBE%" echo probe 2>>"%LOG%"
if not exist "%PROBE%" (>>"%LOG%" echo writability probe failed & goto nowrite)
del /q "%PROBE%" >nul 2>&1
>>"%LOG%" echo writability probe ok
move "%INSTALL%" "%BACKUP%" >>"%LOG%" 2>&1
if errorlevel 1 goto backupfail
{place}
if errorlevel 1 goto placefail
>>"%LOG%" echo new build is in place
{finish}
del /q "%BOOT%" >nul 2>&1
start "" "%APP%"
set /a N=0
:bootwait
if exist "%BOOT%" (>>"%LOG%" echo healthy: boot marker found & rd /s /q "%STAGE%" >>"%LOG%" 2>&1 & exit /b 0)
set /a N+=1
if %N% GEQ {boot_timeout} goto rollback
timeout /t 1 /nobreak >nul
goto bootwait
:nowrite
>>"%FAILED%" echo %NOW% writability
rd /s /q "%STAGE%" >>"%LOG%" 2>&1
start "" "%APP%"
exit /b 7
:backupfail
>>"%FAILED%" echo %NOW% backup
rd /s /q "%STAGE%" >>"%LOG%" 2>&1
start "" "%APP%"
exit /b 8
:placefail
>>"%FAILED%" echo %NOW% place
rd /s /q "%INSTALL%" >>"%LOG%" 2>&1
move "%BACKUP%" "%INSTALL%" >>"%LOG%" 2>&1
rd /s /q "%STAGE%" >>"%LOG%" 2>&1
start "" "%APP%"
exit /b 9
:rollback
>>"%FAILED%" echo %NOW% boot-timeout
rd /s /q "%INSTALL%" >>"%LOG%" 2>&1
move "%BACKUP%" "%INSTALL%" >>"%LOG%" 2>&1
rd /s /q "%STAGE%" >>"%LOG%" 2>&1
start "" "%APP%"
exit /b 10
"#,
        version = plan.version,
        old_version = plan.old_version,
        log = log,
        install = install,
        staged = staged,
        backup = backup,
        boot = boot,
        failed = failed,
        pid = plan.pid,
        parent = parent,
        stage = stage,
        relaunch = relaunch,
        boot_timeout = plan.boot_timeout,
        place = place,
        finish = finish,
    )
}

/// `true` when this platform's helper is a `.cmd`. This is the ONLY place the
/// two script families are chosen; both are always generated and tested.
pub fn native_helper_is_cmd() -> bool {
    #[cfg(windows)]
    {
        true
    }
    #[cfg(not(windows))]
    {
        false
    }
}

/// The helper for this platform.
pub fn helper_script(plan: &InstallPlan) -> String {
    if native_helper_is_cmd() {
        script_cmd(plan)
    } else {
        script_sh(plan)
    }
}

/// Write the helper and start it detached from this process. The caller is
/// expected to exit right after: the helper's first act is to wait for us.
pub fn spawn_helper(paths: &UpdatePaths, script: &str) -> Result<PathBuf> {
    paths.ensure()?;
    let cmd = native_helper_is_cmd();
    let path = paths.helper_script_path(cmd);
    std::fs::write(&path, script)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700));
    }
    #[cfg(windows)]
    {
        std::process::Command::new("cmd")
            .args(["/C", "start", "", "/MIN"])
            .arg(&path)
            .current_dir(paths.root.clone())
            .spawn()?;
    }
    #[cfg(not(windows))]
    {
        std::process::Command::new("/bin/sh")
            .arg(&path)
            .current_dir(&paths.root)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()?;
    }
    Ok(path)
}

// ---------------------------------------------------------------------------
// boot marker
// ---------------------------------------------------------------------------

/// Written once the new build is actually serving. The helper polls for it;
/// "the files moved" is not health.
pub fn write_boot_marker(version: &str) -> Result<PathBuf> {
    let paths = UpdatePaths::global();
    paths.ensure()?;
    let path = paths.boot_marker(version);
    let body = serde_json::json!({
        "version": version,
        "pid": std::process::id(),
        "at": now_secs(),
    });
    std::fs::write(&path, body.to_string())?;
    Ok(path)
}

pub fn now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Startup housekeeping: drop stale boot markers, normalise failure markers and
/// return the versions that are blocked. Cheap, offline, and never destructive.
pub fn startup_scan(paths: &UpdatePaths, current: &str) -> Vec<FailureRecord> {
    let mut blocked = Vec::new();
    // A build that is starting now means no install is in flight: any lock is a
    // leftover from a process that died mid-plan.
    let _ = std::fs::remove_file(paths.install_lock());
    let Ok(dir) = std::fs::read_dir(&paths.root) else {
        return blocked;
    };
    for entry in dir.flatten() {
        let name = entry.file_name().to_string_lossy().to_string();
        if let Some(version) = name.strip_prefix("failed-") {
            if version.is_empty() {
                continue;
            }
            if let Some(rec) = read_failure(paths, version) {
                if is_blacklisted(Some(&rec)) {
                    blocked.push(rec);
                }
            }
        } else if let Some(version) = name.strip_prefix("boot-ok-") {
            // A marker for a version that is not running any more is history.
            if version != current {
                let _ = std::fs::remove_file(entry.path());
            }
        }
    }
    blocked
}
