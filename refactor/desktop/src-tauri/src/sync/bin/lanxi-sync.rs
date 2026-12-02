//! 桌面黑盒驱动入口：
//!
//! ```text
//! lanxi-sync init   --project-dir <目录> --device-id <设备> --server-url <地址>
//! lanxi-sync status --project-dir <目录> [--json]
//! lanxi-sync sync   --project-dir <目录> [--json]
//! ```
//!
//! 退出码：0 完成/状态输出；2 因分支或租约暂停；3 完成但有错误；1 致命错误。

use lanxi_sync::engine::Config;
use lanxi_sync::json::Value;
use lanxi_sync::{Result, SyncEngine, SyncError};
use std::path::PathBuf;
use std::process::ExitCode;

struct Args {
    command: String,
    project_dir: PathBuf,
    device_id: Option<String>,
    server_url: Option<String>,
    workspace_id: Option<String>,
    branch: Option<String>,
    token: Option<String>,
    json: bool,
}

fn main() -> ExitCode {
    match run() {
        Ok(code) => ExitCode::from(code),
        Err(error) => {
            eprintln!("error: {error}");
            ExitCode::from(1)
        }
    }
}

fn run() -> Result<u8> {
    let args = match parse_args() {
        Ok(args) => args,
        Err(error) => {
            eprintln!("{error}");
            print_usage();
            return Ok(1);
        }
    };
    match args.command.as_str() {
        "init" => {
            let config = Config::resolve(
                &args.project_dir,
                args.device_id.as_deref(),
                args.server_url.as_deref(),
                args.workspace_id.as_deref(),
                args.branch.as_deref(),
                args.token.as_deref(),
            )?;
            config.save()?;
            let value = Value::object(vec![
                ("initialized", Value::Bool(true)),
                (
                    "project_dir",
                    Value::str(config.project_dir.to_string_lossy().to_string()),
                ),
                ("workspace_id", Value::str(config.workspace_id)),
                ("device_id", Value::str(config.device_id)),
                ("server_url", Value::str(config.server_url)),
                ("branch", Value::str(config.branch)),
            ]);
            println!("{}", value.serialize());
            Ok(0)
        }
        "status" => {
            let config = resolve_config(&args)?;
            let engine = SyncEngine::new(config)?;
            let status = engine.status()?;
            if args.json {
                println!("{}", status.to_json().serialize());
            } else {
                print_status(&status);
            }
            Ok(0)
        }
        "sync" => {
            let config = resolve_config(&args)?;
            let mut engine = SyncEngine::new(config)?;
            let report = engine.sync_once()?;
            let status = engine.status()?;
            if args.json {
                let value = Value::object(vec![
                    ("report", report.to_json()),
                    ("status", status.to_json()),
                ]);
                println!("{}", value.serialize());
            } else {
                println!(
                    "sync: scanned={} queued={} committed={} applied={} conflicts={} cursor={}->{} ack={}->{}",
                    report.scanned,
                    report.queued,
                    report.uploads_committed,
                    report.events_applied,
                    report.conflicts,
                    report.cursor_before,
                    report.cursor_after,
                    report.ack_before,
                    report.ack_after
                );
                if let Some(reason) = &report.paused_reason {
                    println!("paused: {reason}");
                }
                for warning in &report.warnings {
                    println!("warning: {warning}");
                }
                for error in &report.errors {
                    println!("error: {error}");
                }
            }
            if report.paused {
                Ok(2)
            } else if !report.errors.is_empty() {
                Ok(3)
            } else {
                Ok(0)
            }
        }
        other => Err(SyncError::Config(format!("未知命令 {other}"))),
    }
}

fn resolve_config(args: &Args) -> Result<Config> {
    Config::resolve(
        &args.project_dir,
        args.device_id.as_deref(),
        args.server_url.as_deref(),
        args.workspace_id.as_deref(),
        args.branch.as_deref(),
        args.token.as_deref(),
    )
}

fn parse_args() -> std::result::Result<Args, String> {
    let mut command = None;
    let mut project_dir = None;
    let mut device_id = None;
    let mut server_url = None;
    let mut workspace_id = None;
    let mut branch = None;
    let mut token = None;
    let mut json = false;
    let mut iterator = std::env::args().skip(1);
    while let Some(argument) = iterator.next() {
        match argument.as_str() {
            "--help" | "-h" => {
                print_usage();
                std::process::exit(0);
            }
            "--json" => json = true,
            "--project-dir" => {
                project_dir = Some(PathBuf::from(next_value(&mut iterator, "--project-dir")?))
            }
            "--device-id" => device_id = Some(next_value(&mut iterator, "--device-id")?),
            "--server-url" => server_url = Some(next_value(&mut iterator, "--server-url")?),
            "--workspace-id" => workspace_id = Some(next_value(&mut iterator, "--workspace-id")?),
            "--branch" => branch = Some(next_value(&mut iterator, "--branch")?),
            "--token" => token = Some(next_value(&mut iterator, "--token")?),
            other if other.starts_with('-') => return Err(format!("未知参数 {other}")),
            other => {
                if command.is_some() {
                    return Err(format!("多余的命令 {other}"));
                }
                command = Some(other.to_string());
            }
        }
    }
    let command = command.ok_or_else(|| "缺少命令 init|status|sync".to_string())?;
    let project_dir = project_dir.ok_or_else(|| "缺少 --project-dir".to_string())?;
    Ok(Args {
        command,
        project_dir,
        device_id,
        server_url,
        workspace_id,
        branch,
        token,
        json,
    })
}

fn next_value(
    iterator: &mut impl Iterator<Item = String>,
    flag: &str,
) -> std::result::Result<String, String> {
    iterator
        .next()
        .ok_or_else(|| format!("参数 {flag} 缺少取值"))
}

fn print_usage() {
    eprintln!(
        "用法:\n  lanxi-sync init   --project-dir <目录> --device-id <设备> --server-url <地址> [--workspace-id <ID>] [--branch <分支>] [--token <令牌>]\n  lanxi-sync status --project-dir <目录> [--json]\n  lanxi-sync sync   --project-dir <目录> [--json]\n服务地址只支持 http://，正式桌面集成使用 HTTPS 客户端。"
    );
}

fn print_status(status: &lanxi_sync::StatusReport) {
    println!(
        "project={} workspace={} device={} server={}",
        status.config.project_dir.display(),
        status.config.workspace_id,
        status.config.device_id,
        status.config.server_url
    );
    println!(
        "branch: registered={} state={} ok={}",
        status.config.branch,
        status.branch_state.as_text(),
        status.branch_state.is_ok()
    );
    if let Some(reason) = status.branch_state.paused_reason() {
        println!("paused: {reason}");
    }
    println!(
        "cursor={} last_ack={} sqlite={} unfinished_applications={}",
        status.cursor.last_applied_seq,
        status.cursor.last_ack_seq,
        status.sqlite_version,
        status.unfinished_applications
    );
    for file in &status.local_files {
        println!("file {} {} {}", file.path, file.sha256, file.size);
    }
    for baseline in &status.baselines {
        println!(
            "baseline {} v{} deleted={} sha={}",
            baseline.path,
            baseline.version,
            baseline.deleted,
            baseline.sha256.clone().unwrap_or_else(|| "-".to_string())
        );
    }
    for pending in &status.pending {
        println!(
            "pending {} {} {} status={} attempts={}",
            pending.operation_id, pending.path, pending.op_type, pending.status, pending.attempts
        );
    }
    for conflict in &status.conflicts {
        println!(
            "conflict {} local={:?} remote={:?} local_copy={:?} remote_copy={:?}",
            conflict.path,
            conflict.local_sha256,
            conflict.remote_sha256,
            conflict.local_copy,
            conflict.remote_copy
        );
    }
}
