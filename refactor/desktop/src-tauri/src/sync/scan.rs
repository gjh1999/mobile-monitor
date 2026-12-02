//! 本地文件扫描、过滤与待传内容落盘。
//!
//! 扫描只读取普通文件，跳过符号链接和默认排除项。待传内容复制到
//! `.lanxi-sync/outbox/<sha256>`，后续上传始终使用这份固定字节，避免扫描后
//! 用户继续编辑导致待传内容与队列记录不一致。

use crate::error::{Result, SyncError};
use crate::sha256::sha256_file;
use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::{Component, Path, PathBuf};

pub const STATE_DIR_NAME: &str = ".lanxi-sync";

const EXCLUDED_DIRS: &[&str] = &[
    ".git",
    STATE_DIR_NAME,
    "node_modules",
    "target",
    "dist",
    "build",
    "__pycache__",
    ".venv",
    "venv",
    ".idea",
    ".vscode",
    ".cache",
    ".ssh",
    ".aws",
];

const EXCLUDED_FILE_SUFFIXES: &[&str] = &[
    ".swp",
    ".swo",
    ".tmp",
    ".temp",
    ".crdownload",
    ".part",
    ".lockfile",
];

const EXCLUDED_FILE_NAMES: &[&str] = &[
    ".env",
    ".DS_Store",
    "Thumbs.db",
    "local-config.json",
    "personal-sync.json",
    "local-model-api.json",
];

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScannedFile {
    pub path: String,
    pub sha256: String,
    pub size: u64,
}

#[derive(Clone, Debug, Default)]
pub struct ScanReport {
    pub files: BTreeMap<String, ScannedFile>,
    pub warnings: Vec<String>,
}

pub fn scan_project(project: &Path, state_dir: &Path) -> Result<ScanReport> {
    let mut report = ScanReport::default();
    if !project.is_dir() {
        return Err(SyncError::Config(format!(
            "项目目录不存在: {}",
            project.display()
        )));
    }
    walk(project, project, state_dir, &mut report)?;
    Ok(report)
}

fn walk(project: &Path, current: &Path, state_dir: &Path, report: &mut ScanReport) -> Result<()> {
    let mut entries = match fs::read_dir(current) {
        Ok(entries) => entries.filter_map(|entry| entry.ok()).collect::<Vec<_>>(),
        Err(error) => {
            report
                .warnings
                .push(format!("跳过不可读目录 {}: {error}", current.display()));
            return Ok(());
        }
    };
    entries.sort_by_key(|entry| entry.file_name());

    for entry in entries {
        let path = entry.path();
        if path == state_dir {
            continue;
        }
        let file_name = entry.file_name();
        let file_name = file_name.to_string_lossy();
        let metadata = match fs::symlink_metadata(&path) {
            Ok(metadata) => metadata,
            Err(error) => {
                report
                    .warnings
                    .push(format!("跳过无法读取的路径 {}: {error}", path.display()));
                continue;
            }
        };
        if metadata.file_type().is_symlink() {
            continue;
        }
        if metadata.is_dir() {
            if is_excluded_dir(&file_name) {
                continue;
            }
            walk(project, &path, state_dir, report)?;
            continue;
        }
        if !metadata.is_file() {
            continue;
        }
        if is_excluded_file(&file_name) {
            continue;
        }
        let relative = match path.strip_prefix(project) {
            Ok(relative) => relative,
            Err(_) => continue,
        };
        let relative = relative
            .components()
            .filter_map(|component| match component {
                Component::Normal(text) => Some(text.to_string_lossy().to_string()),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("/");
        if relative.is_empty() || validate_rel_path(&relative).is_err() {
            report
                .warnings
                .push(format!("跳过不合法的相对路径 {}", path.display()));
            continue;
        }
        match sha256_file(&path) {
            Ok((sha256, size)) => {
                report.files.insert(
                    relative.clone(),
                    ScannedFile {
                        path: relative,
                        sha256,
                        size,
                    },
                );
            }
            Err(error) => report
                .warnings
                .push(format!("跳过无法读取的文件 {}: {error}", path.display())),
        }
    }
    Ok(())
}

fn is_excluded_dir(name: &str) -> bool {
    EXCLUDED_DIRS.iter().any(|excluded| name.eq_ignore_ascii_case(excluded))
}

fn is_excluded_file(name: &str) -> bool {
    let ascii_lower = name.to_ascii_lowercase();
    let name = ascii_lower.as_str();
    if name.starts_with(".lanxi-sync-tmp-") {
        return true;
    }
    if name.starts_with(".env.") {
        return true;
    }
    if name.ends_with('~') {
        return true;
    }
    if EXCLUDED_FILE_NAMES.iter().any(|excluded| name.eq_ignore_ascii_case(excluded)) {
        return true;
    }
    EXCLUDED_FILE_SUFFIXES
        .iter()
        .any(|suffix| name.ends_with(suffix))
}

pub fn validate_rel_path(path: &str) -> Result<()> {
    if path.is_empty() {
        return Err(SyncError::Protocol("路径为空".to_string()));
    }
    if path.len() > 4096 {
        return Err(SyncError::Protocol("路径超过 4096 字节".to_string()));
    }
    if path.starts_with('/') || path.contains('\\') || path.contains('\0') || path.contains(':') {
        return Err(SyncError::Protocol(format!(
            "路径必须是 POSIX 风格相对路径且不能包含盘符: {path}"
        )));
    }
    for component in path.split('/') {
        if component.is_empty() || component == "." || component == ".." {
            return Err(SyncError::Protocol(format!(
                "路径包含空、. 或 .. 组件: {path}"
            )));
        }
        if component.ends_with(' ') || component.ends_with('.') {
            return Err(SyncError::Protocol(format!(
                "Windows 不允许组件以空格或点结尾: {path}"
            )));
        }
        if component
            .chars()
            .any(|ch| matches!(ch, '<' | '>' | '"' | '|' | '?' | '*') || ch.is_control())
        {
            return Err(SyncError::Protocol(format!(
                "路径包含 Windows 非法字符: {path}"
            )));
        }
        let stem = component
            .split('.')
            .next()
            .unwrap_or(component)
            .to_ascii_uppercase();
        let reserved = matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL")
            || ((stem.starts_with("COM") || stem.starts_with("LPT"))
                && stem.len() == 4
                && stem.as_bytes()[3].is_ascii_digit());
        if reserved {
            return Err(SyncError::Protocol(format!(
                "路径使用 Windows 保留名: {path}"
            )));
        }
    }
    Ok(())
}

pub fn local_path(project: &Path, relative: &str) -> Result<PathBuf> {
    validate_rel_path(relative)?;
    let mut path = project.to_path_buf();
    for component in relative.split('/') {
        path.push(component);
    }
    Ok(path)
}

/// 把扫描到的内容固定复制到 outbox，并在复制后复核哈希。
pub fn copy_to_outbox(project: &Path, state_dir: &Path, file: &ScannedFile) -> Result<PathBuf> {
    let outbox = state_dir.join("outbox");
    fs::create_dir_all(&outbox)?;
    let target = outbox.join(&file.sha256);
    if target.is_file() {
        if let Ok((sha, size)) = sha256_file(&target) {
            if sha == file.sha256 && size == file.size {
                return Ok(target);
            }
        }
    }
    let source = local_path(project, &file.path)?;
    let temp = outbox.join(format!(
        ".tmp-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos()
    ));
    fs::copy(&source, &temp).map_err(|error| {
        SyncError::Io(io::Error::new(
            error.kind(),
            format!("复制 {} 到 outbox 失败: {error}", file.path),
        ))
    })?;
    let (sha, size) = sha256_file(&temp)?;
    if sha != file.sha256 || size != file.size {
        let _ = fs::remove_file(&temp);
        return Err(SyncError::Protocol(format!(
            "扫描后文件已变化，跳过本轮上传: {}",
            file.path
        )));
    }
    fs::rename(&temp, &target)?;
    Ok(target)
}

pub fn outbox_path(state_dir: &Path, sha256: &str) -> PathBuf {
    state_dir.join("outbox").join(sha256)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_project(name: &str) -> PathBuf {
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("target")
            .join("test-work")
            .join(format!(
                "scan-{name}-{}-{}",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn scans_and_filters() {
        let project = temp_project("filters");
        fs::create_dir_all(project.join("src")).unwrap();
        fs::create_dir_all(project.join("node_modules/pkg")).unwrap();
        fs::create_dir_all(project.join(".git")).unwrap();
        fs::create_dir_all(project.join(".lanxi-sync")).unwrap();
        fs::write(project.join("a.txt"), b"a").unwrap();
        fs::write(project.join("src/b.txt"), b"b").unwrap();
        fs::write(project.join("node_modules/pkg/x.js"), b"x").unwrap();
        fs::write(project.join(".git/HEAD"), b"ref").unwrap();
        fs::write(project.join(".env"), b"secret").unwrap();
        fs::write(project.join("src/.ENV.Local"), b"secret").unwrap();
        fs::create_dir_all(project.join("src/.SSH")).unwrap();
        fs::write(project.join("src/.SSH/id_ed25519"), b"secret").unwrap();
        fs::write(project.join("a.txt.swp"), b"swap").unwrap();
        let report = scan_project(&project, &project.join(STATE_DIR_NAME)).unwrap();
        assert_eq!(
            report.files.keys().cloned().collect::<Vec<_>>(),
            vec!["a.txt".to_string(), "src/b.txt".to_string()]
        );
        assert_eq!(report.files["a.txt"].size, 1);
    }

    #[test]
    fn rejects_unsafe_paths() {
        assert!(validate_rel_path("a/b.txt").is_ok());
        for bad in [
            "",
            "/abs",
            "../x",
            "a/../b",
            "a//b",
            "a\\b",
            "C:/x",
            "./a",
            "a:b",
            "a<b",
            "con",
            "dir/NUL.txt",
            "trail. ",
            "trail.",
        ] {
            assert!(validate_rel_path(bad).is_err(), "{bad} should fail");
        }
    }

    #[test]
    fn outbox_copy_is_content_addressed() {
        let project = temp_project("outbox");
        fs::write(project.join("a.txt"), b"hello").unwrap();
        let state = project.join(STATE_DIR_NAME);
        fs::create_dir_all(&state).unwrap();
        let report = scan_project(&project, &state).unwrap();
        let file = &report.files["a.txt"];
        let path = copy_to_outbox(&project, &state, file).unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"hello");
        assert_eq!(path.file_name().unwrap().to_string_lossy(), file.sha256);
    }
}
