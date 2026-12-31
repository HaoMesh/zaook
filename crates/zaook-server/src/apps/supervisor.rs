//! 模块运行时监督器：实时指标采集始终运行，`monitor` 模块只控制历史持久化与告警；
//! 其余内置模块停用时真实释放后台采集与会话资源，启用时按需拉起。

use std::sync::{Arc, Mutex};

use tokio::{sync::watch, task::JoinHandle};

use crate::{db::Db, metrics::MetricsHub};

#[derive(Default)]
struct CollectorRuntime {
    stop_tx: Option<watch::Sender<bool>>,
    handle: Option<JoinHandle<()>>,
}

/// 统一托管可选内置模块的后台任务生命周期。
///
/// 实时指标属于核心能力，采集任务不随 `monitor` 停用而终止；停用 `monitor`
/// 仅关闭历史持久化与告警触发，避免在 1C1G 低配环境下持续写库。
#[derive(Clone, Default)]
pub struct ModuleSupervisor {
    collector: Arc<Mutex<CollectorRuntime>>,
}

impl ModuleSupervisor {
    pub fn new() -> Self {
        Self::default()
    }

    /// 同步模块状态：确保实时采集任务已启动，并按 `monitor` 启停切换持久化与告警。
    pub fn sync_monitor(&self, enabled: bool, hub: MetricsHub, db: Db) {
        hub.set_monitor_enabled(enabled);
        self.start_collector(hub, db);
    }

    /// 启动实时指标采集任务；若已在运行则幂等跳过。
    pub fn start_collector(&self, hub: MetricsHub, db: Db) {
        let mut guard = self.collector.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(handle) = guard.handle.as_ref()
            && !handle.is_finished()
        {
            return;
        }
        let (stop_tx, stop_rx) = watch::channel(false);
        let handle = crate::metrics::spawn_collector_managed(hub, db, stop_rx);
        guard.stop_tx = Some(stop_tx);
        guard.handle = Some(handle);
    }

    /// 停止实时指标采集任务并回收句柄。
    pub fn stop_collector(&self) {
        let mut guard = self.collector.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(tx) = guard.stop_tx.take() {
            let _ = tx.send(true);
        }
        if let Some(handle) = guard.handle.take() {
            handle.abort();
        }
    }

    /// 实时采集任务是否处于活跃运行状态（用于健康检查与测试验证）。
    pub fn is_collector_running(&self) -> bool {
        let guard = self.collector.lock().unwrap_or_else(|e| e.into_inner());
        guard
            .handle
            .as_ref()
            .is_some_and(|handle| !handle.is_finished())
    }
}

#[cfg(test)]
mod tests {
    use std::{path::Path, time::Duration};

    use super::*;

    #[tokio::test]
    async fn realtime_collector_runs_while_monitor_only_controls_persistence() {
        let db = Db::open(Path::new(":memory:")).unwrap();
        let hub = MetricsHub::new();
        let supervisor = ModuleSupervisor::new();

        assert!(!supervisor.is_collector_running());

        // monitor 关闭时实时采集仍启动并产出样本。
        supervisor.sync_monitor(false, hub.clone(), db.clone());
        assert!(supervisor.is_collector_running());
        assert!(!hub.monitor_enabled());
        for _ in 0..100 {
            if !hub.snapshot().samples.is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        assert!(!hub.snapshot().samples.is_empty());

        // 幂等重复启动不会替换或泄露已有句柄
        supervisor.sync_monitor(true, hub.clone(), db.clone());
        assert!(hub.monitor_enabled());
        assert!(supervisor.is_collector_running());
        supervisor.start_collector(hub.clone(), db.clone());
        assert!(supervisor.is_collector_running());

        // 停用 monitor 不终止实时采集，仅关闭历史持久化与告警
        supervisor.sync_monitor(false, hub.clone(), db.clone());
        assert!(!hub.monitor_enabled());
        assert!(supervisor.is_collector_running());

        supervisor.stop_collector();
        assert!(!supervisor.is_collector_running());

        // 连续多次启停保持稳定
        for _ in 0..3 {
            supervisor.start_collector(hub.clone(), db.clone());
            assert!(supervisor.is_collector_running());
            supervisor.stop_collector();
            assert!(!supervisor.is_collector_running());
        }
    }
}
