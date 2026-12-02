//! 本机协议样例服务，供 C0/负责人黑盒驱动：
//!
//! ```text
//! cargo run --bin lanxi-fixture-server -- --port 18080
//! ```
//!
//! 固定夹具：workspace_W / main / head 40 / p@7 / q 墓碑 / B 已 ACK 40。
//! 默认由 device_A 持有 lease-A-17；`--no-lease` 用于测试首个写入者取得租约。

use lanxi_sync::fixture_server::{FixtureOptions, FixtureServer};
use std::process::ExitCode;
use std::time::Duration;

fn main() -> ExitCode {
    let mut options = FixtureOptions::default();
    let mut iterator = std::env::args().skip(1);
    while let Some(argument) = iterator.next() {
        match argument.as_str() {
            "--port" => match iterator.next().and_then(|value| value.parse::<u16>().ok()) {
                Some(port) => options.port = port,
                None => {
                    eprintln!("--port 需要 0..65535 的整数");
                    return ExitCode::from(1);
                }
            },
            "--host" => match iterator.next() {
                Some(host) => options.host = host,
                None => {
                    eprintln!("--host 需要取值");
                    return ExitCode::from(1);
                }
            },
            "--no-lease" => options.initial_lease_device = None,
            "--b-ack" => match iterator.next().and_then(|value| value.parse::<i64>().ok()) {
                Some(ack) => options.b_initial_ack = ack,
                None => {
                    eprintln!("--b-ack 需要整数");
                    return ExitCode::from(1);
                }
            },
            "--help" | "-h" => {
                println!(
                    "用法: lanxi-fixture-server [--host 127.0.0.1] [--port 0] [--no-lease] [--b-ack 40]"
                );
                return ExitCode::from(0);
            }
            other => {
                eprintln!("未知参数 {other}");
                return ExitCode::from(1);
            }
        }
    }
    let server = match FixtureServer::start(options) {
        Ok(server) => server,
        Err(error) => {
            eprintln!("启动样例服务失败: {error}");
            return ExitCode::from(1);
        }
    };
    println!("LISTENING {}", server.base_url);
    // 进程由外层黑盒用例结束；保持服务存活。
    loop {
        std::thread::sleep(Duration::from_secs(3600));
    }
    #[allow(unreachable_code)]
    {
        drop(server);
        ExitCode::from(0)
    }
}
