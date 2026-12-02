//! 四档项目同步策略与持久化到期时间。
//!
//! - `high`：高优先级，随时可处理已保存变化；
//! - `12h` / `24h`：从最近一次成功同步起计时；
//! - `on-enter`：进入项目后约 5 秒安排一次同步，连续进入合并为一次。
//!
//! 到期时间与最近同步时间保存在本机 SQLite `meta` 表，进程退出后仍保留。

use crate::error::{Result, SyncError};
use crate::json::Value;
use crate::store::{now_epoch, Store};

pub const META_POLICY: &str = "schedule_policy";
pub const META_LAST_SYNC_AT: &str = "schedule_last_sync_at";
pub const META_LAST_SUCCESS_AT: &str = "schedule_last_success_at";
pub const META_NEXT_DUE_AT: &str = "schedule_next_due_at";
pub const META_ENTER_REQUESTED_AT: &str = "schedule_enter_requested_at";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Policy {
    High,
    Every12h,
    Every24h,
    OnEnter,
}

impl Policy {
    pub fn parse(value: &str) -> Option<Policy> {
        match value.trim().to_ascii_lowercase().as_str() {
            "high" | "高优先级" => Some(Policy::High),
            "12h" | "every-12h" | "每12小时" => Some(Policy::Every12h),
            "24h" | "every-24h" | "每24小时" => Some(Policy::Every24h),
            "on-enter" | "enter" | "进入后同步" => Some(Policy::OnEnter),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Policy::High => "high",
            Policy::Every12h => "12h",
            Policy::Every24h => "24h",
            Policy::OnEnter => "on-enter",
        }
    }

    pub fn interval_seconds(self) -> i64 {
        match self {
            Policy::High | Policy::OnEnter => 0,
            Policy::Every12h => 12 * 3600,
            Policy::Every24h => 24 * 3600,
        }
    }
}

#[derive(Clone, Debug)]
pub struct ScheduleState {
    pub policy: Policy,
    pub last_sync_at: Option<i64>,
    pub last_success_at: Option<i64>,
    pub next_due_at: Option<i64>,
    pub enter_requested_at: Option<i64>,
}

impl ScheduleState {
    pub fn load(store: &Store) -> Result<ScheduleState> {
        let policy = store
            .get_meta(META_POLICY)?
            .and_then(|value| Policy::parse(&value))
            .unwrap_or(Policy::High);
        let last_sync_at = read_epoch(store, META_LAST_SYNC_AT)?;
        let last_success_at = read_epoch(store, META_LAST_SUCCESS_AT)?;
        let next_due_at = read_epoch(store, META_NEXT_DUE_AT)?;
        let enter_requested_at = read_epoch(store, META_ENTER_REQUESTED_AT)?;
        let mut state = ScheduleState {
            policy,
            last_sync_at,
            last_success_at,
            next_due_at,
            enter_requested_at,
        };
        if state.next_due_at.is_none() {
            state.next_due_at = default_due(&state, now_epoch());
        }
        Ok(state)
    }

    pub fn save(&self, store: &Store) -> Result<()> {
        store.set_meta(META_POLICY, self.policy.as_str())?;
        write_epoch(store, META_LAST_SYNC_AT, self.last_sync_at)?;
        write_epoch(store, META_LAST_SUCCESS_AT, self.last_success_at)?;
        write_epoch(store, META_NEXT_DUE_AT, self.next_due_at)?;
        write_epoch(store, META_ENTER_REQUESTED_AT, self.enter_requested_at)?;
        Ok(())
    }

    pub fn set_policy(store: &Store, policy: Policy) -> Result<ScheduleState> {
        let mut state = ScheduleState::load(store)?;
        state.policy = policy;
        state.next_due_at = default_due(&state, now_epoch());
        state.save(store)?;
        Ok(state)
    }

    /// 一次同步结束后调用。只有完整成功的同步才重置 12h/24h 计时。
    pub fn mark_sync(store: &Store, success: bool) -> Result<ScheduleState> {
        let mut state = ScheduleState::load(store)?;
        let now = now_epoch();
        state.last_sync_at = Some(now);
        if success {
            state.last_success_at = Some(now);
            state.next_due_at = match state.policy {
                Policy::High => Some(now),
                Policy::Every12h => Some(now + Policy::Every12h.interval_seconds()),
                Policy::Every24h => Some(now + Policy::Every24h.interval_seconds()),
                Policy::OnEnter => None,
            };
        }
        state.save(store)?;
        Ok(state)
    }

    /// 记录进入项目。on-enter 策略下若已有未到期的合并请求，保留最早到期时间。
    pub fn record_enter(store: &Store, delay_ms: u64) -> Result<ScheduleState> {
        let mut state = ScheduleState::load(store)?;
        let now = now_epoch();
        state.enter_requested_at = Some(now);
        if state.policy == Policy::OnEnter {
            let delay_seconds = ((delay_ms + 999) / 1000) as i64;
            let proposed = now + delay_seconds;
            state.next_due_at = match state.next_due_at {
                Some(existing) if existing > now => Some(existing.min(proposed)),
                _ => Some(proposed),
            };
        }
        state.save(store)?;
        Ok(state)
    }

    pub fn is_due(&self, now: i64) -> bool {
        match self.policy {
            Policy::High => true,
            Policy::OnEnter => self.next_due_at.map(|due| now >= due).unwrap_or(false),
            Policy::Every12h | Policy::Every24h => {
                self.next_due_at.map(|due| now >= due).unwrap_or(true)
            }
        }
    }

    pub fn to_json(&self) -> Value {
        let now = now_epoch();
        Value::object(vec![
            ("policy", Value::str(self.policy.as_str())),
            (
                "interval_seconds",
                Value::Int(self.policy.interval_seconds()),
            ),
            ("last_sync_at", option_epoch(self.last_sync_at)),
            ("last_success_at", option_epoch(self.last_success_at)),
            ("next_due_at", option_epoch(self.next_due_at)),
            ("due", Value::Bool(self.is_due(now))),
            (
                "enter_requested_at",
                option_epoch(self.enter_requested_at),
            ),
        ])
    }
}

fn default_due(state: &ScheduleState, now: i64) -> Option<i64> {
    match state.policy {
        Policy::High => Some(now),
        Policy::Every12h => Some(
            state
                .last_success_at
                .map(|value| value + Policy::Every12h.interval_seconds())
                .unwrap_or(now),
        ),
        Policy::Every24h => Some(
            state
                .last_success_at
                .map(|value| value + Policy::Every24h.interval_seconds())
                .unwrap_or(now),
        ),
        Policy::OnEnter => None,
    }
}

fn read_epoch(store: &Store, key: &str) -> Result<Option<i64>> {
    Ok(store
        .get_meta(key)?
        .filter(|value| !value.trim().is_empty())
        .and_then(|value| value.parse::<i64>().ok()))
}

fn write_epoch(store: &Store, key: &str, value: Option<i64>) -> Result<()> {
    match value {
        Some(number) => store.set_meta(key, &number.to_string()),
        None => store.delete_meta(key),
    }
}

fn option_epoch(value: Option<i64>) -> Value {
    match value {
        Some(number) => Value::Int(number),
        None => Value::Null,
    }
}

pub fn parse_policy(value: &str) -> Result<Policy> {
    Policy::parse(value).ok_or_else(|| {
        SyncError::Config(format!(
            "未知同步策略 {value}；可选 high|12h|24h|on-enter"
        ))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn store(name: &str) -> Store {
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("target")
            .join("test-work")
            .join(format!(
                "schedule-{name}-{}-{}",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ));
        Store::open(&dir).unwrap()
    }

    #[test]
    fn twelve_hour_policy_waits_for_last_success() {
        let store = store("12h");
        let state = ScheduleState::set_policy(&store, Policy::Every12h).unwrap();
        assert!(state.is_due(now_epoch()));
        let state = ScheduleState::mark_sync(&store, true).unwrap();
        assert!(!state.is_due(now_epoch()));
        let due = state.next_due_at.unwrap();
        assert!(due >= now_epoch() + 11 * 3600);
        let reloaded = ScheduleState::load(&store).unwrap();
        assert_eq!(reloaded.policy, Policy::Every12h);
        assert_eq!(reloaded.next_due_at, state.next_due_at);
    }

    #[test]
    fn enter_coalesces_and_delays_five_seconds() {
        let store = store("enter");
        ScheduleState::set_policy(&store, Policy::OnEnter).unwrap();
        let first = ScheduleState::record_enter(&store, 5000).unwrap();
        let due = first.next_due_at.unwrap();
        assert!(due >= now_epoch() + 4);
        assert!(!first.is_due(now_epoch()));
        let second = ScheduleState::record_enter(&store, 5000).unwrap();
        assert_eq!(second.next_due_at, Some(due));
        assert_eq!(second.enter_requested_at.is_some(), true);
    }
}
