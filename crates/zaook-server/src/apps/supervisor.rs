//! 模块运行时监督器：确保内置面板应用停用时真实释放后台采集与会话资源，启用时按需拉起。

use std::sync::{Arc, Mutex};

use tokio::{sync::watch, task::JoinHandle};

use crate::{db::Db, metrics::MetricsHub};

#[derive(Default)]
struct MonitorRuntime {
    stop_tx: Option<watch::Sender<bool>>,
    handle: Option<JoinHandle<()>>,
}

/// 统一托管可选内置模块的后台任务生命周期。
///
/// 停用模块时不再仅仅隐藏路由，而是同步终止其后台采集任务与活跃会话，
/// 避免在 1C1G 低配环境下持续消耗 CPU/内存。
#[derive(Clone, Default)]
pub struct ModuleSupervisor {
    monitor: Arc<Mutex<MonitorRuntime>>,
}

impl ModuleSupervisor {
    pub fn new() -> Self {
        Self::default()
    }

    /// 按当前模块启用状态初始化后台运行时（仅在 `monitor` 启用时拉起采集器）。
    pub fn sync_monitor(&self, enabled: bool, hub: MetricsHub, db: Db) {
        if enabled {
            self.start_monitor(hub, db);
        } else {
            self.stop_monitor();
        }
    }

    /// 启动监控后台采样任务；若已在运行则幂等跳过。
    pub fn start_monitor(&self, hub: MetricsHub, db: Db) {
        let mut guard = self.monitor.lock().unwrap_or_else(|e| e.into_inner());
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

    /// 停止监控后台采样任务并回收句柄。
    pub fn stop_monitor(&self) {
        let mut guard = self.monitor.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(tx) = guard.stop_tx.take() {
            let _ = tx.send(true);
        }
        if let Some(handle) = guard.handle.take() {
            handle.abort();
        }
    }

    /// 监控采集器是否处于活跃运行状态（用于健康检查与测试验证）。
    pub fn is_monitor_running(&self) -> bool {
        let guard = self.monitor.lock().unwrap_or_else(|e| e.into_inner());
        guard
            .handle
            .as_ref()
            .is_some_and(|handle| !handle.is_finished())
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::*;

    #[tokio::test]
    async fn monitor_supervisor_starts_and_stops_cleanly_without_leaks() {
        let db = Db::open(Path::new(":memory:")).unwrap();
        let hub = MetricsHub::new();
        let supervisor = ModuleSupervisor::new();

        assert!(!supervisor.is_monitor_running());

        supervisor.sync_monitor(true, hub.clone(), db.clone());
        assert!(supervisor.is_monitor_running());

        // 幂等重复启动不会替换或泄露已有句柄
        supervisor.start_monitor(hub.clone(), db.clone());
        assert!(supervisor.is_monitor_running());

        supervisor.sync_monitor(false, hub.clone(), db.clone());
        assert!(!supervisor.is_monitor_running());

        // 连续多次启停保持稳定
        for _ in 0..3 {
            supervisor.start_monitor(hub.clone(), db.clone());
            assert!(supervisor.is_monitor_running());
            supervisor.stop_monitor();
            assert!(!supervisor.is_monitor_running());
        }
    }
}
