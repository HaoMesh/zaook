use super::*;
use nsh_base::{TreeEntry, TreeItem, TreeItemPress, dock::*, toolbar, tree};
use nsh_core::t;

const NAV: &str = "navigation";
const PREVIEW: &str = "preview";
const OTHER: &str = "other";
const ANALYSIS: &str = "analysis";

fn directory_items(state: &Files) -> Vec<TreeItem> {
    let pane = state.current();
    let mut items = vec![TreeItem::new("home:/", t!("files_ui.home"))];
    let mut paths = |section: &'static str, title: String, paths: &[String]| {
        if !paths.is_empty() {
            items.push(
                TreeItem::new(section, title).children(
                    paths
                        .iter()
                        .map(|path| TreeItem::new(format!("{section}:{path}"), path.clone())),
                ),
            );
        }
    };
    state
        .bookmarks
        .with(|v| paths("marks", t!("files_ui.bookmarks"), v));
    paths(
        "places",
        t!("files_ui.places"),
        &["/home", "/tmp", "/var/log", "/etc"].map(String::from),
    );
    pane.history
        .with(|v| paths("recent", t!("files_ui.recent"), v));
    // Show exactly the server-authorized directories of this page. Expanding
    // the group needs no extra directory walks or speculative requests.
    pane.entries.with(|entries| {
        let current = TreeItem::new("here", pane.path()).children(
            entries
                .iter()
                .filter(|e| e.kind == "dir")
                .map(|e| TreeItem::new(format!("here:{}", e.path), e.name.clone())),
        );
        if !current.children.is_empty() {
            items.insert(1, current);
        }
    });
    items
}

fn destination(id: &str) -> Option<&str> {
    id.split_once(':').map(|(_, path)| path)
}

fn tree_row(state: &Files, entry: &TreeEntry) -> View {
    let id = entry.id.clone();
    let target = id.clone();
    let hover = state.clone();
    let drop_target = state.drop_target;
    let folder = entry.folder;
    let icon = match id.split(':').next() {
        Some("home") => Icon::Home,
        Some("recent") => Icon::Clock,
        Some("marks") => Icon::Bookmark,
        Some("places") if folder => Icon::HardDrive,
        Some("here") if folder => Icon::FolderOpen,
        _ => Icon::Folder,
    };
    let row = row()
        .w_full()
        .h(px(30.0))
        .min_w(px(0.0))
        .pl(px(6.0 + entry.depth as f32 * 12.0))
        .pr(px(6.0))
        .gap(px(5.0))
        .rounded(px(5.0))
        .bg(move || {
            let highlighted = destination(&target)
                .is_some_and(|path| drop_target.with(|v| v.as_deref() == Some(path)));
            if highlighted {
                theme().primary.opacity(0.16)
            } else {
                theme().background.opacity(0.0)
            }
        })
        .on_mouse_move(move |e: &MouseEvent| {
            if let Some(path) = destination(&id) {
                hover_target(&hover, path, true, e.page_position.x.0, e.page_position.y.0);
            }
        });
    row.when(folder, |r| {
        r.child(
            ui_icon(Icon::ChevronRight, 11.0)
                .app_class("group-aria-expanded:rotate-90")
                .text_color(move || theme().muted_foreground),
        )
    })
    .child(ui_icon(icon, 14.0).text_color(move || {
        if folder {
            theme().primary
        } else {
            theme().muted_foreground
        }
    }))
    .child(
        text(entry.label.clone())
            .flex_1()
            .min_w(px(0.0))
            .truncate()
            .text_size(px(12.0))
            .font_weight(if folder {
                FontWeight::MEDIUM
            } else {
                FontWeight::NORMAL
            })
            .text_color(move || theme().foreground)
            .tooltip(text_tooltip(
                destination(&entry.id).unwrap_or(&entry.label).to_owned(),
            )),
    )
}

fn sidebar(state: Files, dock: ComponentRef<DockArea>, compact: Memo<bool>) -> View {
    let bookmarks = state.bookmarks;
    let toggle = state.clone();
    let selected = state.clone();
    let items = state.clone();
    let rows = state.clone();
    let open = move |id: &str| {
        if let Some(path) = destination(id) {
            state.analysis.set(false);
            if state.current().path() != path {
                state.current().go(path.to_owned());
            }
            if compact.get_untracked()
                && let Some(api) = dock.api::<DockAreaApi>()
            {
                api.set_dock_open(DockPlacement::Left, false);
            }
        }
    };
    let press = open.clone();
    let marked = computed(move || {
        let path = selected.current().path();
        bookmarks.with(|v| v.contains(&path))
    });
    view().flex_1().w_full().min_h(px(0.0)).min_w(px(0.0)).flex_col().bg(move || theme().background)
        .child(tree().flex_1().min_h(px(0.0)).w_full()
            .accessibility_label(t!("files_ui.navigation"))
            .items(move || directory_items(&items))
            .default_expanded(vec!["marks".into(), "places".into(), "recent".into()])
            .reveal(true)
            .list_class("p-1")
            .item_class("group rounded-md hover:bg-accent selected:bg-primary/10 focus-visible:border focus-visible:border-primary")
            .render_item(move |entry: &TreeEntry| tree_row(&rows, entry))
            .on_item_press(move |event: &TreeItemPress| {
                if event.clicks < 2 { press(&event.id); }
            })
            .on_action(move |id: &SharedString| open(id)))
        .child(button().m(px(6.0)).h(px(30.0)).flex_none().rounded(px(6.0)).flex_row().items_center().justify_center().gap(px(5.0))
            .hover(|s| s.bg(move || theme().accent))
            .on_press(move || {
                let path = toggle.current().path();
                bookmarks.update(|v| {
                    if let Some(i) = v.iter().position(|s| *s == path) { v.remove(i); } else { v.push(path); }
                });
                #[cfg(target_arch = "wasm32")]
                bookmarks.with_untracked(|paths| browser::store_bookmarks(paths));
            })
            .child(ui_icon(Icon::BookmarkPlus, 14.0).text_color(move || theme().primary))
            .child(text(move || if marked.get() { t!("files_ui.unmark") } else { t!("files_ui.bookmark") })
                .truncate().text_size(px(12.0)).text_color(move || theme().foreground)))
}

fn layout() -> DockAreaLayout {
    let mut nav = DockRegion::new(DockLayout::tabs().panel(NAV));
    nav.size = Some(px(188.0));
    let mut preview = DockRegion::new(DockLayout::tabs().panel(PREVIEW));
    preview.size = Some(px(272.0));
    preview.collapsible = Some(false);
    DockAreaLayout::new(
        DockLayout::h_split()
            .child(
                DockLayout::tabs()
                    .panel(ANALYSIS)
                    .panel("0")
                    .active_index(1),
                None,
            )
            .child(DockLayout::tabs().panel(OTHER), None),
    )
    .with_dock(DockPlacement::Left, nav)
    .with_dock(DockPlacement::Right, preview)
    .normalized()
}

// The first group has a single live file pane. Dock owns sizes and the
// drawers, while our history model chooses which directory it displays.
fn with_tabs(
    mut layout: DockAreaLayout,
    count: usize,
    active: usize,
    analysis: bool,
) -> DockAreaLayout {
    if let DockNode::Split { children, .. } = &mut layout.center
        && let Some(DockNode::Tabs {
            panels,
            active_index,
            ..
        }) = children.first_mut()
    {
        panels.truncate(count + 1);
        for i in panels.len() - 1..count {
            panels.push(PanelId::from(i.to_string()));
        }
        *active_index = if analysis { 0 } else { active + 1 };
    }
    layout
}

fn tab(state: Files, tab: &DockTab) -> View {
    let active = tab.active;
    let title = row().h(px(32.0)).px(px(8.0)).gap(px(5.0));
    let (icon, label) = match tab.panel.as_str() {
        NAV => (Icon::FolderOpen, t!("files_ui.navigation")),
        ANALYSIS => (Icon::PieChart, t!("files_ui.analysis")),
        PREVIEW => (Icon::Eye, t!("files_ui.preview")),
        OTHER => (Icon::Columns, t!("files_ui.right")),
        key => {
            let index = key.parse::<usize>().expect("directory panel id");
            let tabs = state.tabs;
            let current = state.tab;
            let pane = state.panes[0];
            let path = move || {
                if current.get() == index {
                    pane.path()
                } else {
                    tabs.with(|v| v.get(index).map(|t| t.path.clone()).unwrap_or_default())
                }
            };
            let analysis = state.analysis;
            return title
                .child(
                    ui_icon(Icon::Folder, 14.0)
                        .text_color(move || theme().color("folder").unwrap_or(theme().primary)),
                )
                .child(
                    text(move || tab_label(&path()))
                        .text_size(px(12.0))
                        .max_w(px(132.0))
                        .truncate()
                        .text_color(move || {
                            if active {
                                theme().foreground
                            } else {
                                theme().muted_foreground
                            }
                        })
                        .tooltip(text_tooltip(path)),
                )
                .child(when(
                    move || !analysis.get() && tabs.with(Vec::len) > 1,
                    move || {
                        let close = state.clone();
                        button()
                            .w(px(18.0))
                            .h(px(18.0))
                            .items_center()
                            .justify_center()
                            .rounded(px(4.0))
                            .hover(|s| s.bg(move || theme().accent))
                            .accessibility_label(t!("files_ui.tab_close"))
                            .on_press(move || close_tab(&close, index))
                            .child(
                                text("×")
                                    .text_size(px(13.0))
                                    .text_color(move || theme().muted_foreground),
                            )
                    },
                ));
        }
    };
    title
        .child(ui_icon(icon, 14.0).text_color(move || theme().muted_foreground))
        .child(
            text(label)
                .text_size(px(12.0))
                .font_weight(FontWeight::MEDIUM)
                .text_color(move || {
                    if active {
                        theme().foreground
                    } else {
                        theme().muted_foreground
                    }
                }),
        )
}

fn controls(
    state: Files,
    dock: ComponentRef<DockArea>,
    nav_open: Signal<bool>,
    open_terminal: Rc<dyn Fn(String)>,
) -> impl IntoElement {
    let search = state.clone();
    let refresh = state.clone();
    let terminal = state.clone();
    let split = state.clone();
    let dual = state.dual;
    let layout_open = state.layout_open;
    let layout_ref = element_ref();
    let layout_owner = state.clone();
    let tabs = state.tabs;
    let analysis = state.analysis;
    toolbar()
        .w_full()
        .min_w(px(0.0))
        .flex_none()
        .flex_wrap()
        .items_center()
        .gap(px(3.0))
        .px(px(6.0))
        .py(px(3.0))
        .accessibility_label(t!("files_ui.title"))
        .child(icon_button(
            Icon::FolderOpen,
            t!("files_ui.navigation"),
            move || nav_open.get(),
            || false,
            move || {
                if let Some(api) = dock.api::<DockAreaApi>() {
                    api.toggle_dock(DockPlacement::Left);
                }
            },
        ))
        .child(label_button(
            Icon::Search,
            t!("files_ui.global_search"),
            || false,
            move || search::open(&search),
        ))
        .child(icon_button(
            Icon::Refresh,
            t!("files_ui.refresh"),
            || false,
            move || analysis.get(),
            move || refresh.current().load(),
        ))
        .child(icon_button(
            Icon::Plus,
            t!("files_ui.tab_new"),
            || false,
            move || tabs.with(Vec::len) >= TAB_LIMIT,
            move || add_tab(&state),
        ))
        .child(view().flex_1())
        .child(icon_button(
            Icon::Terminal,
            t!("terminal_ui.open_terminal"),
            || false,
            move || analysis.get(),
            move || open_terminal(terminal.current().path()),
        ))
        .child(icon_button(
            Icon::Columns,
            t!("files_ui.dual_pane"),
            move || dual.get(),
            move || analysis.get(),
            move || {
                let enabled = !dual.get_untracked();
                dual.set(enabled);
                if enabled {
                    split.panes[1].load();
                } else {
                    split.focus.set(0);
                }
                split.save_layout();
            },
        ))
        .child(
            icon_button(
                Icon::Sliders,
                t!("files_ui.layout"),
                move || layout_open.get(),
                move || analysis.get(),
                move || layout_open.update(|v| *v = !*v),
            )
            .element_ref(&layout_ref),
        )
        .child(when(layout_open, move || {
            actions::layout_panel(layout_owner.clone(), layout_ref)
        }))
}

pub(super) fn workspace(state: Files, open_terminal: Rc<dyn Fn(String)>) -> View {
    let area = component_ref::<DockArea>();
    let nav_open = signal(true);
    let width = signal(1000.0_f32);
    let compact = computed(move || width.get() < 760.0);
    let layout = signal(layout());
    let tabs = state.tabs;
    let count = computed(move || tabs.with(Vec::len));
    let active = state.tab;
    let analysis = state.analysis;
    let dual = state.dual;
    let preview = state.preview_pane;
    let focus = state.focus;
    let [left, right] = state.panes;
    let show_preview = computed(move || {
        let min_width = if dual.get() { 1350.0 } else { 1080.0 };
        !analysis.get()
            && width.get() >= min_width
            && preview.get()
            && [left, right][focus.get()].selected.with(Option::is_some)
    });
    let batches = state.clone();
    let headings = state.clone();
    let panels = state.clone();
    let switching = state.clone();
    let dock = dock_area()
        .component_ref(&area)
        .w_full()
        .h_full()
        // A directory tab must not be detached into a second simultaneous
        // view of the same selection. Dock handles and drawers stay live.
        .locked(true)
        .compact(move || compact.get())
        .layout(move || with_tabs(layout.get(), count.get(), active.get(), analysis.get()))
        .on_layout_change(move |next: &DockAreaLayout| {
            batch(|| {
                layout.set(next.clone());
                if let DockNode::Split { children, .. } = &next.center
                    && let Some(DockNode::Tabs { active_index, .. }) = children.first()
                {
                    if *active_index == 0 {
                        analysis.set(true);
                    } else if analysis.get_untracked()
                        || *active_index != active.get_untracked() + 1
                    {
                        pick_tab(&switching, *active_index - 1);
                    }
                }
            });
        })
        .on_dock_open_change(move |event: &DockAreaEvent| {
            if let DockAreaEvent::DockOpenChange(DockPlacement::Left, open) = event {
                nav_open.set(*open);
            }
        })
        .panels(move || {
            let mut other = DockPanelOptions::new(OTHER);
            other.visible = Some(dual.get() && !analysis.get());
            let mut detail = DockPanelOptions::new(PREVIEW);
            detail.visible = Some(show_preview.get());
            vec![other, detail]
        })
        .tab_bar_class("flex-row items-center h-8 bg-muted/50 border-b border-border")
        .tab_class("hover:bg-accent selected:bg-card selected:border-b-2 selected:border-primary")
        .group_class("bg-card overflow-hidden")
        .drawer_class("bg-card shadow-lg")
        .backdrop_class("bg-foreground/25")
        .handle_class("w-px bg-border group-hover:bg-primary group-active:bg-primary")
        .handle_thumb_class("w-1 h-8 rounded-full bg-muted-foreground/40 group-hover:bg-primary")
        .handle_accessibility_label(t!("files_ui.resize"))
        .render_tab(move |entry: &DockTab| tab(headings.clone(), entry))
        .render_panel(move |panel: &DockPanel| {
            let owner = panels.clone();
            match panel.id.as_str() {
                NAV => sidebar(owner, area, compact).into_element(),
                PREVIEW => when(
                    move || show_preview.get(),
                    move || preview_panel(owner.clone()),
                )
                .into_element(),
                ANALYSIS => when(analysis, move || scan::panel(owner.clone())).into_element(),
                OTHER => when(
                    move || dual.get() && !analysis.get(),
                    move || pane(owner.clone(), right),
                )
                .into_element(),
                key => {
                    let idx = key.parse::<usize>().expect("directory panel id");
                    when(
                        move || !analysis.get() && active.get() == idx,
                        move || pane(owner.clone(), left),
                    )
                    .into_element()
                }
            }
        });
    view()
        .flex_1()
        .w_full()
        .min_h(px(0.0))
        .min_w(px(0.0))
        .flex_col()
        .overflow_hidden()
        .bg(move || theme().card)
        .child(controls(state.clone(), area, nav_open, open_terminal))
        .child(when(
            move || !analysis.get(),
            move || actions::batch_bar(batches.clone()),
        ))
        .child(
            view()
                .flex_1()
                .w_full()
                .min_h(px(0.0))
                .min_w(px(0.0))
                .overflow_hidden()
                .on_layout(move |bounds: &Bounds<Points>| width.set(bounds.size.width.0))
                .child(dock),
        )
        .child(when(
            move || !analysis.get(),
            move || shelf::bar(state.clone()),
        ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn changing_tabs_preserves_resized_panels_and_directory_identity() {
        let mut area = layout();
        area.left.as_mut().unwrap().size = Some(px(256.0));
        let mut expanded = with_tabs(area, TAB_LIMIT, TAB_LIMIT - 1, false);
        let DockNode::Split {
            children, sizes, ..
        } = &mut expanded.center
        else {
            panic!()
        };
        let id = children[0].id();
        sizes[0] = Some(px(420.0));
        let DockNode::Tabs {
            panels,
            active_index,
            ..
        } = &children[0]
        else {
            panic!()
        };
        assert_eq!(panels[*active_index].as_str(), "7");
        let closed = with_tabs(expanded, 1, 0, true);
        assert_eq!(closed.left.unwrap().size, Some(px(256.0)));
        let DockNode::Split {
            children, sizes, ..
        } = closed.center
        else {
            panic!()
        };
        assert_eq!(sizes[0], Some(px(420.0)));
        assert_eq!(children[0].id(), id);
        let DockNode::Tabs {
            panels,
            active_index,
            ..
        } = &children[0]
        else {
            panic!()
        };
        assert_eq!(panels.len(), 2);
        assert_eq!(panels[*active_index].as_str(), ANALYSIS);
        assert_eq!(destination("marks:/tmp/a:b"), Some("/tmp/a:b"));
        assert_eq!(destination("marks"), None);
    }
}
