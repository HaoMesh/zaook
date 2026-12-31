//! 只管理窗口几何与堆叠顺序，不持有页面、任务或 PTY 会话。

use std::collections::HashMap;

use crate::Page;

pub const MAX_WINDOWS: usize = 8;
pub const TOPBAR_HEIGHT: f32 = 32.0;
pub const DOCK_RESERVE: f32 = 72.0;
pub const CASCADE_STEP: f32 = 32.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct WindowId(pub u32);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum AppId {
    Overview,
    Monitor,
    Files,
    Terminal,
    Services,
    Cron,
    Logs,
    Agents,
    Docker,
    Website,
    Certificate,
    Database,
    Firewall,
    Ssh,
    Mail,
    Ftp,
    Backups,
    Toolbox,
    HealthCenter,
    Resources,
    Events,
    Channels,
    Connections,
    Bots,
    Approvals,
    Connectors,
    Modules,
    Settings,
}

impl AppId {
    pub const ALL: [Self; 28] = [
        Self::Overview,
        Self::Monitor,
        Self::Files,
        Self::Terminal,
        Self::Services,
        Self::Cron,
        Self::Logs,
        Self::Agents,
        Self::Docker,
        Self::Website,
        Self::Certificate,
        Self::Database,
        Self::Firewall,
        Self::Ssh,
        Self::Mail,
        Self::Ftp,
        Self::Backups,
        Self::Toolbox,
        Self::HealthCenter,
        Self::Resources,
        Self::Events,
        Self::Channels,
        Self::Connections,
        Self::Bots,
        Self::Approvals,
        Self::Connectors,
        Self::Modules,
        Self::Settings,
    ];

    pub const DOCK_APPS: [Self; 6] = [
        Self::Overview,
        Self::Terminal,
        Self::Files,
        Self::Docker,
        Self::Services,
        Self::Settings,
    ];

    pub const DESKTOP_SHORTCUTS: [Self; 6] = Self::DOCK_APPS;

    pub fn from_page(page: Page) -> Self {
        match page {
            Page::Overview => Self::Overview,
            Page::Monitor | Page::Processes => Self::Monitor,
            Page::AgentRooms
            | Page::AgentMerges
            | Page::AgentRepos
            | Page::AgentProviders
            | Page::AgentSettings => Self::Agents,
            Page::MailInbox
            | Page::MailDrafts
            | Page::MailOutbox
            | Page::MailSent
            | Page::MailTrash
            | Page::MailAccounts
            | Page::MailLocal => Self::Mail,
            Page::Files => Self::Files,
            Page::Terminal => Self::Terminal,
            Page::Services => Self::Services,
            Page::Cron => Self::Cron,
            Page::Logs => Self::Logs,
            Page::Docker => Self::Docker,
            Page::Firewall => Self::Firewall,
            Page::Website => Self::Website,
            Page::Certificate => Self::Certificate,
            Page::Database => Self::Database,
            Page::Ssh => Self::Ssh,
            Page::Ftp => Self::Ftp,
            Page::Backups => Self::Backups,
            Page::Toolbox => Self::Toolbox,
            Page::HealthCenter => Self::HealthCenter,
            Page::Resources => Self::Resources,
            Page::Events => Self::Events,
            Page::Channels => Self::Channels,
            Page::Connections => Self::Connections,
            Page::Bots => Self::Bots,
            Page::Approvals => Self::Approvals,
            Page::Connectors => Self::Connectors,
            Page::Apps => Self::Modules,
            Page::Settings => Self::Settings,
        }
    }

    pub fn to_page(self) -> Page {
        match self {
            Self::Overview => Page::Overview,
            Self::Monitor => Page::Monitor,
            Self::Agents => Page::AgentRooms,
            Self::Files => Page::Files,
            Self::Terminal => Page::Terminal,
            Self::Services => Page::Services,
            Self::Cron => Page::Cron,
            Self::Logs => Page::Logs,
            Self::Docker => Page::Docker,
            Self::Website => Page::Website,
            Self::Certificate => Page::Certificate,
            Self::Database => Page::Database,
            Self::Firewall => Page::Firewall,
            Self::Ssh => Page::Ssh,
            Self::Mail => Page::MailInbox,
            Self::Ftp => Page::Ftp,
            Self::Backups => Page::Backups,
            Self::Toolbox => Page::Toolbox,
            Self::HealthCenter => Page::HealthCenter,
            Self::Resources => Page::Resources,
            Self::Events => Page::Events,
            Self::Channels => Page::Channels,
            Self::Connections => Page::Connections,
            Self::Bots => Page::Bots,
            Self::Approvals => Page::Approvals,
            Self::Connectors => Page::Connectors,
            Self::Modules => Page::Apps,
            Self::Settings => Page::Settings,
        }
    }

    pub fn min_size(self) -> (f32, f32) {
        match self {
            Self::Terminal => (520.0, 340.0),
            Self::Files => (760.0, 480.0),
            Self::Docker => (680.0, 440.0),
            _ => (560.0, 380.0),
        }
    }

    pub fn default_size(self) -> (f32, f32) {
        match self {
            Self::Terminal => (760.0, 480.0),
            Self::Files => (960.0, 620.0),
            _ => (840.0, 560.0),
        }
    }

    pub fn storage_key(self) -> &'static str {
        match self {
            Self::Overview => "overview",
            Self::Monitor => "monitor",
            Self::Files => "files",
            Self::Terminal => "terminal",
            Self::Services => "services",
            Self::Cron => "cron",
            Self::Logs => "logs",
            Self::Agents => "agents",
            Self::Docker => "docker",
            Self::Website => "website",
            Self::Certificate => "certificate",
            Self::Database => "database",
            Self::Firewall => "firewall",
            Self::Ssh => "ssh",
            Self::Mail => "mail",
            Self::Ftp => "ftp",
            Self::Backups => "backups",
            Self::Toolbox => "toolbox",
            Self::HealthCenter => "health-center",
            Self::Resources => "resources",
            Self::Events => "events",
            Self::Channels => "channels",
            Self::Connections => "connections",
            Self::Bots => "bots",
            Self::Approvals => "approvals",
            Self::Connectors => "connectors",
            Self::Modules => "modules",
            Self::Settings => "settings",
        }
    }

    pub fn from_storage_key(key: &str) -> Option<Self> {
        Some(match key {
            "overview" => Self::Overview,
            "monitor" => Self::Monitor,
            "files" => Self::Files,
            "terminal" => Self::Terminal,
            "services" => Self::Services,
            "cron" => Self::Cron,
            "logs" => Self::Logs,
            "agents" => Self::Agents,
            "docker" => Self::Docker,
            "website" => Self::Website,
            "certificate" => Self::Certificate,
            "database" => Self::Database,
            "firewall" => Self::Firewall,
            "ssh" => Self::Ssh,
            "mail" => Self::Mail,
            "ftp" => Self::Ftp,
            "backups" => Self::Backups,
            "toolbox" => Self::Toolbox,
            "health-center" => Self::HealthCenter,
            "resources" => Self::Resources,
            "events" => Self::Events,
            "channels" => Self::Channels,
            "connections" => Self::Connections,
            "bots" => Self::Bots,
            "approvals" => Self::Approvals,
            "connectors" => Self::Connectors,
            "modules" => Self::Modules,
            "settings" => Self::Settings,
            _ => return None,
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SnapZone {
    Left,
    Right,
    Maximize,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SnapPreview {
    pub id: WindowId,
    pub rect: Rect,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl Rect {
    fn maximized(app: AppId, (vw, vh): (f32, f32)) -> Self {
        Self {
            x: 0.0,
            y: TOPBAR_HEIGHT,
            w: vw,
            h: (vh - TOPBAR_HEIGHT - DOCK_RESERVE).max(app.min_size().1),
        }
    }

    fn clamped(self, app: AppId, viewport: (f32, f32)) -> Self {
        let bounds = Self::maximized(app, viewport);
        let (min_w, min_h) = app.min_size();
        // 视口比最小尺寸还小时，优先保留最小尺寸，并让标题栏贴住左上角。
        let w = self.w.clamp(min_w, bounds.w.max(min_w));
        let h = self.h.clamp(min_h, bounds.h);
        Self {
            x: self.x.clamp(0.0, (bounds.w - w).max(0.0)),
            y: self.y.clamp(TOPBAR_HEIGHT, TOPBAR_HEIGHT + (bounds.h - h)),
            w,
            h,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WindowMode {
    Normal,
    Minimized,
    Maximized,
}

#[derive(Clone, Debug, PartialEq)]
pub struct DesktopWindow {
    pub id: WindowId,
    pub app: AppId,
    pub rect: Rect,
    /// 仅最大化（含从最大化最小化）时有值，保留原尺寸直到取消最大化。
    pub restore_rect: Option<Rect>,
    pub z_index: u32,
    pub mode: WindowMode,
}

impl DesktopWindow {
    fn fit(&mut self, viewport: (f32, f32)) {
        self.rect = if self.restore_rect.is_some() {
            Rect::maximized(self.app, viewport)
        } else {
            self.rect.clamped(self.app, viewport)
        };
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DesktopError {
    WindowLimitReached { max: usize },
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct DesktopState {
    // 按创建顺序存放，切换焦点只修改层级，不重排视图。
    windows: Vec<DesktopWindow>,
    saved: HashMap<AppId, Rect>,
    last_id: u32,
}

impl DesktopState {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn windows(&self) -> &[DesktopWindow] {
        &self.windows
    }

    pub fn get(&self, id: WindowId) -> Option<&DesktopWindow> {
        self.windows.iter().find(|w| w.id == id)
    }

    fn get_mut(&mut self, id: WindowId) -> Option<&mut DesktopWindow> {
        self.windows.iter_mut().find(|w| w.id == id)
    }

    pub fn find_by_app(&self, app: AppId) -> Option<&DesktopWindow> {
        self.windows.iter().find(|w| w.app == app)
    }

    pub fn active_window(&self) -> Option<&DesktopWindow> {
        self.windows
            .iter()
            .filter(|w| w.mode != WindowMode::Minimized)
            .max_by_key(|w| w.z_index)
    }

    pub fn is_focused(&self, app: AppId) -> bool {
        self.active_window().is_some_and(|w| w.app == app)
    }

    pub fn is_visible(&self, app: AppId) -> bool {
        self.find_by_app(app)
            .is_some_and(|w| w.mode != WindowMode::Minimized)
    }

    pub fn is_minimized(&self, app: AppId) -> bool {
        self.find_by_app(app)
            .is_some_and(|w| w.mode == WindowMode::Minimized)
    }

    pub fn saved_geometry(&self) -> Vec<(AppId, Rect)> {
        self.saved.iter().map(|(&app, &rect)| (app, rect)).collect()
    }

    pub fn load_saved(&mut self, items: impl IntoIterator<Item = (AppId, Rect)>) {
        self.saved.clear();
        self.saved.extend(items);
    }

    pub fn clear_saved(&mut self) {
        self.saved.clear();
    }

    pub fn reset_layout(&mut self) {
        self.windows.clear();
        self.clear_saved();
    }

    pub fn open(&mut self, app: AppId, viewport: (f32, f32)) -> Result<WindowId, DesktopError> {
        if let Some(window) = self.find_by_app(app) {
            let id = window.id;
            if window.mode == WindowMode::Minimized {
                self.restore(id, viewport);
            } else {
                self.focus(id);
            }
            return Ok(id);
        }

        let count = self.windows.len();
        if count >= MAX_WINDOWS {
            return Err(DesktopError::WindowLimitReached { max: MAX_WINDOWS });
        }

        let id = loop {
            self.last_id = self.last_id.wrapping_add(1);
            let candidate = WindowId(self.last_id);
            if self.get(candidate).is_none() {
                break candidate;
            }
        };
        let rect = if let Some(&saved) = self.saved.get(&app) {
            saved.clamped(app, viewport)
        } else {
            let bounds = Rect::maximized(app, viewport);
            let (w, h) = app.default_size();
            let offset = count as f32 * CASCADE_STEP;
            Rect {
                x: (bounds.w - w) / 2.0 + offset,
                y: TOPBAR_HEIGHT + (bounds.h - h) / 2.0 + offset,
                w,
                h,
            }
            .clamped(app, viewport)
        };
        self.saved.insert(app, rect);
        self.windows.push(DesktopWindow {
            id,
            app,
            rect,
            restore_rect: None,
            z_index: count as u32 + 1,
            mode: WindowMode::Normal,
        });
        Ok(id)
    }

    pub fn dock_toggle(
        &mut self,
        app: AppId,
        viewport: (f32, f32),
    ) -> Result<WindowId, DesktopError> {
        if let Some(active) = self.active_window().filter(|w| w.app == app) {
            let id = active.id;
            self.minimize(id);
            Ok(id)
        } else {
            self.open(app, viewport)
        }
    }

    // 层级始终为 1..=窗口总数；移除或置顶时只需补齐空档，不累积计数。
    fn lower_above(&mut self, z_index: u32) {
        for window in &mut self.windows {
            if window.z_index > z_index {
                window.z_index -= 1;
            }
        }
    }

    pub fn close(&mut self, id: WindowId) -> bool {
        let Some(index) = self.windows.iter().position(|w| w.id == id) else {
            return false;
        };
        let removed = self.windows.remove(index);
        self.lower_above(removed.z_index);
        true
    }

    /// 最小化窗口只能通过 restore 或 open 重新激活。
    pub fn focus(&mut self, id: WindowId) -> bool {
        let top = self.windows.len() as u32;
        let Some(index) = self
            .windows
            .iter()
            .position(|w| w.id == id && w.mode != WindowMode::Minimized)
        else {
            return false;
        };
        let previous = self.windows[index].z_index;
        if previous != top {
            self.lower_above(previous);
            self.windows[index].z_index = top;
        }
        true
    }

    pub fn minimize(&mut self, id: WindowId) -> bool {
        let Some(window) = self.get_mut(id) else {
            return false;
        };
        window.mode = WindowMode::Minimized;
        true
    }

    pub fn restore(&mut self, id: WindowId, viewport: (f32, f32)) -> bool {
        let Some(window) = self.get_mut(id) else {
            return false;
        };
        window.mode = if window.restore_rect.is_some() {
            WindowMode::Maximized
        } else {
            WindowMode::Normal
        };
        window.fit(viewport);
        self.focus(id)
    }

    pub fn toggle_maximize(&mut self, id: WindowId, viewport: (f32, f32)) -> bool {
        let Some(index) = self.windows.iter().position(|w| w.id == id) else {
            return false;
        };
        if self.windows[index].mode == WindowMode::Maximized {
            let restored = self.windows[index].restore_rect.take().unwrap();
            self.windows[index].rect = restored;
        } else {
            let app = self.windows[index].app;
            let current = self.windows[index].rect;
            let normal = *self.windows[index].restore_rect.get_or_insert(current);
            self.saved.entry(app).or_insert(normal);
        }
        self.restore(id, viewport)
    }

    pub fn move_to(&mut self, id: WindowId, x: f32, y: f32, viewport: (f32, f32)) -> bool {
        let Some(window) = self.get_mut(id).filter(|w| w.mode == WindowMode::Normal) else {
            return false;
        };
        window.rect = Rect {
            x,
            y,
            ..window.rect
        }
        .clamped(window.app, viewport);
        let (app, rect) = (window.app, window.rect);
        self.saved.insert(app, rect);
        true
    }

    pub fn resize_to(&mut self, id: WindowId, rect: Rect, viewport: (f32, f32)) -> bool {
        let Some(window) = self.get_mut(id).filter(|w| w.mode == WindowMode::Normal) else {
            return false;
        };
        window.rect = rect.clamped(window.app, viewport);
        let (app, rect) = (window.app, window.rect);
        self.saved.insert(app, rect);
        true
    }

    pub fn snap_rect(&self, id: WindowId, zone: SnapZone, viewport: (f32, f32)) -> Option<Rect> {
        let window = self.get(id).filter(|w| w.mode != WindowMode::Minimized)?;
        let (min_w, min_h) = window.app.min_size();
        let top = TOPBAR_HEIGHT;
        let bottom = viewport.1 - DOCK_RESERVE;
        let height = (bottom - top).max(min_h);
        Some(match zone {
            SnapZone::Left => {
                let w = (viewport.0 / 2.0).max(min_w).min(viewport.0);
                Rect {
                    x: 0.0,
                    y: top,
                    w,
                    h: height,
                }
            }
            SnapZone::Right => {
                let w = (viewport.0 / 2.0).max(min_w).min(viewport.0);
                Rect {
                    x: viewport.0 - w,
                    y: top,
                    w,
                    h: height,
                }
            }
            SnapZone::Maximize => Rect {
                x: 0.0,
                y: top,
                w: viewport.0,
                h: height,
            },
        })
    }

    pub fn snap_to(&mut self, id: WindowId, zone: SnapZone, viewport: (f32, f32)) -> bool {
        let Some(rect) = self.snap_rect(id, zone, viewport) else {
            return false;
        };
        if zone == SnapZone::Maximize {
            return self.toggle_maximize(id, viewport);
        }
        let Some(window) = self.get_mut(id) else {
            return false;
        };
        if window.mode == WindowMode::Maximized {
            window.mode = WindowMode::Normal;
            window.restore_rect = None;
        }
        if !self.resize_to(id, rect, viewport) {
            return false;
        }
        self.focus(id)
    }

    pub fn clamp_to_viewport(&mut self, viewport: (f32, f32)) {
        for window in &mut self.windows {
            window.fit(viewport);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const VIEWPORT: (f32, f32) = (1440.0, 1000.0);

    #[test]
    fn all_routes_round_trip_and_core_dock_order_is_fixed() {
        assert!(AppId::ALL.contains(&AppId::Database));
        assert_eq!(AppId::Database.to_page(), Page::from_url("#/database"));
        assert_eq!(AppId::Database.storage_key(), Page::Database.slug());
        assert!(!Page::Database.is_core());
        assert!(AppId::ALL.contains(&AppId::Firewall));
        assert_eq!(AppId::Firewall.to_page(), Page::from_url("#/firewall"));
        assert_eq!(AppId::Firewall.storage_key(), Page::Firewall.slug());
        assert_eq!(AppId::from_storage_key("firewall"), Some(AppId::Firewall));
        assert!(!Page::Firewall.is_core());
        assert!(AppId::ALL.contains(&AppId::Ssh));
        assert_eq!(AppId::Ssh.to_page(), Page::from_url("#/ssh"));
        assert_eq!(AppId::Ssh.storage_key(), Page::Ssh.slug());
        assert_eq!(AppId::from_storage_key("ssh"), Some(AppId::Ssh));
        assert!(!Page::Ssh.is_core());
        assert!(AppId::ALL.contains(&AppId::Agents));
        assert_eq!(AppId::Agents.to_page(), Page::from_url("#/agents"));
        assert_eq!(
            AppId::from_storage_key(AppId::Agents.storage_key()),
            Some(AppId::Agents)
        );
        assert_eq!(AppId::from_storage_key("agents"), Some(AppId::Agents));
        assert!(AppId::ALL.contains(&AppId::Mail));
        assert_eq!(AppId::Mail.to_page(), Page::from_url("#/mail"));
        assert_eq!(
            AppId::from_storage_key(AppId::Mail.storage_key()),
            Some(AppId::Mail)
        );
        assert!(!Page::MailInbox.is_core());
        for app in AppId::ALL {
            assert_eq!(AppId::from_page(app.to_page()), app);
        }
        assert_eq!(
            AppId::DOCK_APPS.map(AppId::to_page),
            [
                Page::Overview,
                Page::Terminal,
                Page::Files,
                Page::Docker,
                Page::Services,
                Page::Settings
            ]
        );
    }

    #[test]
    fn limit_counts_minimized_windows_but_not_reopens() {
        let mut state = DesktopState::new();
        for &app in &AppId::ALL[..8] {
            state.open(app, VIEWPORT).unwrap();
        }
        let first = state.windows()[0].id;
        state.minimize(first);
        assert_eq!(
            state.open(AppId::Mail, VIEWPORT),
            Err(DesktopError::WindowLimitReached { max: 8 })
        );
        assert_eq!(state.open(AppId::Overview, VIEWPORT), Ok(first));
        assert!(state.is_focused(AppId::Overview));
        assert_eq!(state.windows().len(), 8);
        assert!(state.close(first));
        assert!(!state.close(first));
        let new_id = state.open(AppId::Mail, VIEWPORT).unwrap();
        assert_ne!(new_id, first);
        assert_eq!(state.windows().len(), 8);
        assert!(state.is_focused(AppId::Mail));
    }

    #[test]
    fn focus_keeps_unique_layers_and_stable_window_order() {
        let mut state = DesktopState::new();
        let a = state.open(AppId::Overview, VIEWPORT).unwrap();
        let b = state.open(AppId::Monitor, VIEWPORT).unwrap();
        let c = state.open(AppId::Logs, VIEWPORT).unwrap();
        assert_eq!(state.active_window().unwrap().id, c);
        for id in [a, b, c, b, b] {
            assert!(state.focus(id));
            assert_eq!(state.active_window().unwrap().id, id);
            let windows = state.windows();
            assert_eq!([windows[0].id, windows[1].id, windows[2].id], [a, b, c]);
            for (i, w) in windows.iter().enumerate() {
                assert!(windows[..i].iter().all(|other| other.z_index != w.z_index));
            }
        }
        state.minimize(b);
        assert!(!state.focus(b));
        assert_eq!(state.active_window().unwrap().id, c);
        state.close(c);
        assert_eq!(state.active_window().unwrap().id, a);
        state.minimize(a);
        assert!(state.active_window().is_none());
    }

    #[test]
    fn maximize_round_trip_preserves_custom_rect_even_through_minimize() {
        let mut state = DesktopState::new();
        let id = state.open(AppId::Terminal, VIEWPORT).unwrap();
        let original = Rect {
            x: 50.5,
            y: 88.0,
            w: 700.0,
            h: 415.0,
        };
        state.resize_to(id, original, VIEWPORT);
        for minimize in [false, true] {
            assert!(state.toggle_maximize(id, VIEWPORT));
            let window = state.get(id).unwrap();
            assert_eq!(window.mode, WindowMode::Maximized);
            assert_eq!(window.restore_rect, Some(original));
            assert_eq!(
                window.rect,
                Rect {
                    x: 0.0,
                    y: 32.0,
                    w: 1440.0,
                    h: 896.0
                }
            );
            assert!(!state.move_to(id, 42.0, 42.0, VIEWPORT));
            assert!(!state.resize_to(id, original, VIEWPORT));
            if minimize {
                state.minimize(id);
                state.open(AppId::Terminal, VIEWPORT).unwrap();
                assert_eq!(state.get(id).unwrap().mode, WindowMode::Maximized);
            }
            assert!(state.toggle_maximize(id, VIEWPORT));
            let window = state.get(id).unwrap();
            assert_eq!(window.mode, WindowMode::Normal);
            assert_eq!(window.rect, original);
            assert_eq!(window.restore_rect, None);
        }
    }

    #[test]
    fn cascade_and_viewport_bounds_respect_bars_and_minimum_size() {
        let mut state = DesktopState::new();
        let a = state.open(AppId::Overview, VIEWPORT).unwrap();
        let b = state.open(AppId::Monitor, VIEWPORT).unwrap();
        let first = state.get(a).unwrap().rect;
        assert_eq!((first.x, first.y), (300.0, 200.0));
        let second = state.get(b).unwrap().rect;
        assert_eq!((second.x, second.y), (332.0, 232.0));

        assert!(state.move_to(a, -5.0, -40.0, VIEWPORT));
        assert_eq!(
            state.get(a).unwrap().rect,
            Rect {
                x: 0.0,
                y: 32.0,
                ..first
            }
        );
        let small = Rect {
            x: 2000.0,
            y: 1000.0,
            w: 1.0,
            h: 0.0,
        };
        assert!(state.resize_to(a, small, VIEWPORT));
        assert_eq!(
            state.get(a).unwrap().rect,
            Rect {
                x: 880.0,
                y: 548.0,
                w: 560.0,
                h: 380.0
            }
        );

        state.minimize(b);
        assert!(!state.move_to(b, 0.0, 32.0, VIEWPORT));
        assert!(!state.resize_to(b, small, VIEWPORT));
        state.toggle_maximize(b, VIEWPORT);
        state.clamp_to_viewport((800.0, 600.0));
        assert_eq!(
            state.get(b).unwrap().rect,
            Rect {
                x: 0.0,
                y: 32.0,
                w: 800.0,
                h: 496.0
            }
        );
        assert_eq!(
            state.get(a).unwrap().rect,
            Rect {
                x: 240.0,
                y: 148.0,
                w: 560.0,
                h: 380.0
            }
        );
        state.toggle_maximize(b, (800.0, 600.0));
        assert_eq!(
            state.get(b).unwrap().rect,
            Rect {
                x: 0.0,
                y: 32.0,
                w: 800.0,
                h: 496.0
            }
        );
        state.clamp_to_viewport((320.0, 200.0));
        assert_eq!(
            state.get(b).unwrap().rect,
            Rect {
                x: 0.0,
                y: 32.0,
                w: 560.0,
                h: 380.0
            }
        );
    }

    #[test]
    fn dock_opens_minimizes_restores_and_raises_background_window() {
        let mut state = DesktopState::new();
        let app = AppId::Files;
        assert!(!state.is_visible(app));
        assert!(!state.is_minimized(app));
        let id = state.dock_toggle(app, VIEWPORT).unwrap();
        assert!(state.is_focused(app));
        assert_eq!(state.dock_toggle(app, VIEWPORT), Ok(id));
        assert!(state.is_minimized(app));
        assert!(!state.is_visible(app));
        assert!(state.active_window().is_none());
        assert_eq!(state.dock_toggle(app, VIEWPORT), Ok(id));
        assert_eq!(state.get(id).unwrap().mode, WindowMode::Normal);
        assert!(state.is_focused(app));
        state.dock_toggle(AppId::Docker, VIEWPORT).unwrap();
        assert!(state.is_visible(app));
        assert!(!state.is_focused(app));
        assert_eq!(state.dock_toggle(app, VIEWPORT), Ok(id));
        assert!(state.is_focused(app));
        assert_eq!(state.windows().len(), 2);
    }

    #[test]
    fn snap_rect_respects_workspace_bounds_min_width_and_maximize() {
        let mut state = DesktopState::new();
        assert_eq!(
            state.snap_rect(WindowId(99), SnapZone::Left, VIEWPORT),
            None
        );
        let id = state.open(AppId::Files, VIEWPORT).unwrap();
        let (min_w, min_h) = AppId::Files.min_size();
        let workspace_h = (VIEWPORT.1 - TOPBAR_HEIGHT - DOCK_RESERVE).max(min_h);
        assert_eq!(
            state.snap_rect(id, SnapZone::Left, VIEWPORT),
            Some(Rect {
                x: 0.0,
                y: TOPBAR_HEIGHT,
                w: 760.0,
                h: workspace_h
            })
        );
        let right = state
            .snap_rect(id, SnapZone::Right, (1000.0, 800.0))
            .unwrap();
        assert_eq!(right.w, min_w);
        assert!(right.w <= 1000.0);
        assert_eq!(right.x, 1000.0 - right.w);
        assert_eq!(right.y, TOPBAR_HEIGHT);
        assert_eq!(
            state.snap_rect(id, SnapZone::Maximize, VIEWPORT),
            Some(Rect {
                x: 0.0,
                y: TOPBAR_HEIGHT,
                w: VIEWPORT.0,
                h: workspace_h
            })
        );
        let narrow_left = state.snap_rect(id, SnapZone::Left, (600.0, 500.0)).unwrap();
        assert_eq!(narrow_left.x, 0.0);
        assert_eq!(narrow_left.w, 600.0);
        state.minimize(id);
        for zone in [SnapZone::Left, SnapZone::Right, SnapZone::Maximize] {
            assert_eq!(state.snap_rect(id, zone, VIEWPORT), None);
        }
    }

    #[test]
    fn snap_to_left_right_maximize_and_minimized_returns_false() {
        let mut state = DesktopState::new();
        let a = state.open(AppId::Overview, VIEWPORT).unwrap();
        let _b = state.open(AppId::Monitor, VIEWPORT).unwrap();
        let left = state.snap_rect(a, SnapZone::Left, VIEWPORT).unwrap();
        assert!(state.snap_to(a, SnapZone::Left, VIEWPORT));
        let wa = state.get(a).unwrap();
        assert_eq!(wa.rect, left);
        assert_eq!(wa.mode, WindowMode::Normal);
        assert_eq!(wa.restore_rect, None);
        assert!(state.is_focused(AppId::Overview));

        assert!(state.snap_to(a, SnapZone::Maximize, VIEWPORT));
        assert_eq!(state.get(a).unwrap().mode, WindowMode::Maximized);
        assert!(state.toggle_maximize(a, VIEWPORT));
        assert_eq!(state.get(a).unwrap().mode, WindowMode::Normal);
        assert_eq!(state.get(a).unwrap().rect, left);

        let right = state.snap_rect(a, SnapZone::Right, VIEWPORT).unwrap();
        assert!(state.snap_to(a, SnapZone::Maximize, VIEWPORT));
        assert!(state.snap_to(a, SnapZone::Right, VIEWPORT));
        let wa = state.get(a).unwrap();
        assert_eq!(wa.mode, WindowMode::Normal);
        assert_eq!(wa.restore_rect, None);
        assert_eq!(wa.rect, right);

        state.minimize(a);
        for zone in [SnapZone::Left, SnapZone::Right, SnapZone::Maximize] {
            assert!(!state.snap_to(a, zone, VIEWPORT));
            assert!(!state.snap_to(WindowId(999), zone, VIEWPORT));
        }
    }

    #[test]
    fn saved_geometry_restores_on_reopen_and_resets_to_default() {
        let mut state = DesktopState::new();
        let id = state.open(AppId::Overview, VIEWPORT).unwrap();
        assert!(state.move_to(id, 120.0, 96.0, VIEWPORT));
        let moved = state.get(id).unwrap().rect;
        assert!(state.toggle_maximize(id, VIEWPORT));
        assert_eq!(
            state
                .saved_geometry()
                .into_iter()
                .find(|(app, _)| *app == AppId::Overview)
                .map(|(_, r)| r),
            Some(moved)
        );
        assert!(state.close(id));
        let saved = state.saved_geometry();

        let mut restored_state = DesktopState::new();
        restored_state.load_saved(saved.clone());
        let reopened = restored_state.open(AppId::Overview, VIEWPORT).unwrap();
        assert_eq!(restored_state.get(reopened).unwrap().rect, moved);

        let mut clamped_state = DesktopState::new();
        clamped_state.load_saved(saved);
        let small_vp = (700.0, 500.0);
        let clamped_id = clamped_state.open(AppId::Overview, small_vp).unwrap();
        let clamped = clamped_state.get(clamped_id).unwrap().rect;
        assert_eq!(clamped.x, 0.0);
        assert_eq!(clamped.y, TOPBAR_HEIGHT);
        assert_eq!(clamped.w, 700.0);
        assert_eq!(clamped.h, 396.0);

        restored_state.reset_layout();
        assert!(restored_state.windows().is_empty());
        assert!(restored_state.saved_geometry().is_empty());
        let fresh = restored_state.open(AppId::Overview, VIEWPORT).unwrap();
        assert_eq!(
            restored_state.get(fresh).unwrap().rect,
            Rect {
                x: 300.0,
                y: 200.0,
                w: 840.0,
                h: 560.0
            }
        );
    }

    #[test]
    fn app_id_storage_keys_round_trip_and_ignore_unknown() {
        for app in AppId::ALL {
            assert_eq!(AppId::from_storage_key(app.storage_key()), Some(app));
        }
        assert_eq!(AppId::from_storage_key("unknown"), None);
        assert_eq!(AppId::from_storage_key(""), None);
    }
}
