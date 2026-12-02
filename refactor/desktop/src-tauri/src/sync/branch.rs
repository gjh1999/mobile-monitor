//! Git 分支与进行中操作核对。
//!
//! 不调用外部 git 命令：直接读取 `.git/HEAD` 与 Git 自己写入的状态文件。
//! 非 Git 项目返回 `NotGit`，允许同步；Git 项目必须位于登记分支且没有未结束的
//! merge/rebase/cherry-pick/revert。

use std::path::{Path, PathBuf};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BranchState {
    Ok { branch: String },
    NotGit,
    Detached { head: String },
    Mismatch { expected: String, actual: String },
    OperationInProgress { operation: String },
    Unreadable { reason: String },
}

impl BranchState {
    pub fn is_ok(&self) -> bool {
        matches!(self, BranchState::Ok { .. } | BranchState::NotGit)
    }

    pub fn current_branch(&self) -> Option<&str> {
        match self {
            BranchState::Ok { branch } => Some(branch),
            BranchState::Mismatch { actual, .. } => Some(actual),
            _ => None,
        }
    }

    pub fn paused_reason(&self) -> Option<String> {
        match self {
            BranchState::Ok { .. } | BranchState::NotGit => None,
            BranchState::Detached { head } => Some(format!("git_detached_head:{head}")),
            BranchState::Mismatch { expected, actual } => Some(format!(
                "branch_mismatch:expected={expected},actual={actual}"
            )),
            BranchState::OperationInProgress { operation } => {
                Some(format!("git_operation_in_progress:{operation}"))
            }
            BranchState::Unreadable { reason } => Some(format!("git_state_unreadable:{reason}")),
        }
    }

    pub fn as_text(&self) -> String {
        match self {
            BranchState::Ok { branch } => format!("ok:{branch}"),
            BranchState::NotGit => "not_git".to_string(),
            BranchState::Detached { head } => format!("detached:{head}"),
            BranchState::Mismatch { expected, actual } => {
                format!("mismatch:{actual}!={expected}")
            }
            BranchState::OperationInProgress { operation } => {
                format!("operation_in_progress:{operation}")
            }
            BranchState::Unreadable { reason } => format!("unreadable:{reason}"),
        }
    }
}

pub fn inspect(project: &Path, expected_branch: &str) -> BranchState {
    let git_dir = match resolve_git_dir(project) {
        Some(dir) => dir,
        None => return BranchState::NotGit,
    };
    let head = match std::fs::read_to_string(git_dir.join("HEAD")) {
        Ok(text) => text,
        Err(error) => {
            return BranchState::Unreadable {
                reason: format!("读取 HEAD 失败: {error}"),
            }
        }
    };
    let head = head.trim();
    let actual = match head.strip_prefix("ref: refs/heads/") {
        Some(branch) => branch.to_string(),
        None => {
            return BranchState::Detached {
                head: head.to_string(),
            }
        }
    };

    if let Some(operation) = detect_operation(&git_dir) {
        return BranchState::OperationInProgress { operation };
    }

    let expected = expected_branch.trim();
    if !expected.is_empty() && actual != expected {
        return BranchState::Mismatch {
            expected: expected.to_string(),
            actual,
        };
    }
    BranchState::Ok { branch: actual }
}

/// 读取当前 HEAD 指向的提交 SHA（供 P3 交接记录登记 `base_commit`）。
///
/// 只读 `.git/HEAD`、松散引用和 `packed-refs`；不调用外部 git 命令。
/// 非 Git、未出生分支或无法解析时返回 `None`。
pub fn head_commit(project: &Path) -> Option<String> {
    let git_dir = resolve_git_dir(project)?;
    let head = std::fs::read_to_string(git_dir.join("HEAD")).ok()?;
    let head = head.trim();
    if let Some(reference) = head.strip_prefix("ref:") {
        let reference = reference.trim();
        if let Ok(text) = std::fs::read_to_string(git_dir.join(reference)) {
            let sha = text.trim();
            if !sha.is_empty() {
                return Some(sha.to_string());
            }
        }
        let packed = std::fs::read_to_string(git_dir.join("packed-refs")).ok()?;
        for line in packed.lines() {
            let line = line.trim();
            if line.starts_with('#') || line.starts_with('^') {
                continue;
            }
            if let Some((sha, name)) = line.split_once(' ') {
                if name.trim() == reference {
                    return Some(sha.to_string());
                }
            }
        }
        return None;
    }
    if head.is_empty() {
        None
    } else {
        Some(head.to_string())
    }
}

fn resolve_git_dir(project: &Path) -> Option<PathBuf> {
    let dot_git = project.join(".git");
    let metadata = std::fs::metadata(&dot_git).ok()?;
    if metadata.is_dir() {
        return Some(dot_git);
    }
    if metadata.is_file() {
        let content = std::fs::read_to_string(&dot_git).ok()?;
        let target = content
            .lines()
            .find_map(|line| line.strip_prefix("gitdir:"))
            .map(str::trim)?;
        let path = PathBuf::from(target);
        return Some(if path.is_absolute() {
            path
        } else {
            project.join(path)
        });
    }
    None
}

fn detect_operation(git_dir: &Path) -> Option<String> {
    let markers = [
        ("MERGE_HEAD", "merge"),
        ("CHERRY_PICK_HEAD", "cherry-pick"),
        ("REVERT_HEAD", "revert"),
        ("BISECT_LOG", "bisect"),
    ];
    for (file, name) in markers {
        if git_dir.join(file).exists() {
            return Some(name.to_string());
        }
    }
    if git_dir.join("rebase-merge").is_dir() || git_dir.join("rebase-apply").is_dir() {
        return Some("rebase".to_string());
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_project(name: &str) -> PathBuf {
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("target")
            .join("test-work")
            .join(format!(
                "branch-{name}-{}-{}",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ));
        std::fs::create_dir_all(dir.join(".git")).unwrap();
        dir
    }

    fn set_branch(project: &Path, branch: &str) {
        std::fs::write(
            project.join(".git").join("HEAD"),
            format!("ref: refs/heads/{branch}\n"),
        )
        .unwrap();
    }

    #[test]
    fn branch_checks() {
        let project = temp_project("checks");
        set_branch(&project, "main");
        assert_eq!(
            inspect(&project, "main"),
            BranchState::Ok {
                branch: "main".to_string()
            }
        );
        set_branch(&project, "feature");
        assert!(matches!(
            inspect(&project, "main"),
            BranchState::Mismatch { .. }
        ));
        assert!(inspect(&project, "main").paused_reason().is_some());
        set_branch(&project, "main");
        std::fs::write(project.join(".git").join("MERGE_HEAD"), "deadbeef\n").unwrap();
        assert_eq!(
            inspect(&project, "main"),
            BranchState::OperationInProgress {
                operation: "merge".to_string()
            }
        );
        std::fs::remove_file(project.join(".git").join("MERGE_HEAD")).unwrap();
        std::fs::write(project.join(".git").join("HEAD"), "deadbeef\n").unwrap();
        assert!(matches!(
            inspect(&project, "main"),
            BranchState::Detached { .. }
        ));
    }

    #[test]
    fn non_git_project_is_allowed() {
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("target")
            .join("test-work")
            .join(format!("branch-nogit-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        assert_eq!(inspect(&dir, "main"), BranchState::NotGit);
        assert!(inspect(&dir, "main").is_ok());
    }
}
