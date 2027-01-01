//! 剪贴板采集暂停/恢复状态机（支持定时 N 分钟后自动恢复）

use serde::Serialize;
use std::sync::Mutex;

/// 对外暴露的暂停状态快照
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct PauseStatus {
    pub paused: bool,
    pub resume_at_ms: Option<i64>,
}

/// 内部可变状态
#[derive(Debug, Clone, Copy)]
struct PauseState {
    paused: bool,
    resume_at_ms: Option<i64>,
}

/// 线程安全暂停控制器
pub struct PauseController {
    state: Mutex<PauseState>,
}

impl PauseController {
    pub fn new(initial_paused: bool) -> Self {
        Self {
            state: Mutex::new(PauseState {
                paused: initial_paused,
                resume_at_ms: None,
            }),
        }
    }

    /// 暂停采集；若指定 duration_minutes，则在到达目标时间后自动恢复
    pub fn pause(&self, duration_minutes: Option<u64>, now_ms: i64) -> PauseStatus {
        let resume_at_ms = duration_minutes
            .filter(|&mins| mins > 0)
            .map(|mins| now_ms.saturating_add((mins as i64).saturating_mul(60_000)));
        if let Ok(mut guard) = self.state.lock() {
            guard.paused = true;
            guard.resume_at_ms = resume_at_ms;
        }
        PauseStatus {
            paused: true,
            resume_at_ms,
        }
    }

    /// 立即恢复采集
    pub fn resume(&self) -> PauseStatus {
        if let Ok(mut guard) = self.state.lock() {
            guard.paused = false;
            guard.resume_at_ms = None;
        }
        PauseStatus {
            paused: false,
            resume_at_ms: None,
        }
    }

    /// 检查当前是否处于暂停状态
    ///
    /// 返回 `(当前是否暂停, 是否刚刚触发了定时自动恢复)`。
    pub fn is_paused_now(&self, now_ms: i64) -> (bool, bool) {
        let Ok(mut guard) = self.state.lock() else {
            return (false, false);
        };
        if !guard.paused {
            return (false, false);
        }
        if let Some(resume_at) = guard.resume_at_ms {
            if now_ms >= resume_at {
                guard.paused = false;
                guard.resume_at_ms = None;
                return (false, true);
            }
        }
        (true, false)
    }

    /// 读取当前暂停状态（顺带结算已到期的自动恢复）
    pub fn status(&self, now_ms: i64) -> PauseStatus {
        let _ = self.is_paused_now(now_ms);
        self.state
            .lock()
            .map(|guard| PauseStatus {
                paused: guard.paused,
                resume_at_ms: guard.resume_at_ms,
            })
            .unwrap_or(PauseStatus {
                paused: false,
                resume_at_ms: None,
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_manual_pause_and_resume() {
        let controller = PauseController::new(false);
        assert_eq!(controller.is_paused_now(1_000), (false, false));

        let paused = controller.pause(None, 1_000);
        assert!(paused.paused);
        assert_eq!(paused.resume_at_ms, None);
        assert_eq!(controller.is_paused_now(9_999_999), (true, false));

        let resumed = controller.resume();
        assert!(!resumed.paused);
        assert_eq!(controller.is_paused_now(10_000_000), (false, false));
    }

    #[test]
    fn test_timed_auto_resume() {
        let controller = PauseController::new(false);
        let status = controller.pause(Some(5), 10_000);
        assert_eq!(status.resume_at_ms, Some(10_000 + 300_000));

        // 未到期前保持暂停
        assert_eq!(controller.is_paused_now(10_000 + 299_999), (true, false));
        // 到达时间自动恢复并通知调用方
        assert_eq!(controller.is_paused_now(10_000 + 300_000), (false, true));
        // 第二次检查不再重复报告“刚刚自动恢复”
        assert_eq!(controller.is_paused_now(10_000 + 300_001), (false, false));
    }
}
