# zaook 前端 UI 规范（统一布局与组件体系）

> 适用范围：`crates/zaook-web` 全部页面、内置面板应用、插件宿主界面（`plugin_ui`）以及后续新增模块。
> 规范代码实现：`crates/zaook-web/src/ui_layout.rs`（布局原语）、`crates/zaook-web/src/ui.rs`（基础控件与弹窗）、`crates/zaook-web/src/icons.rs`（图标）。
> 视觉基准：文件管理器 `crates/zaook-web/src/files_ui/`（只读参考，不得修改）。

本规范是**强制性**的：新增页面、重构旧页面、开发插件界面时，只允许通过本文列出的原语拼装骨架与表格，不允许在页面里重复手写页头、工具栏、行样式、空态与 `max_w` 留白。

---

## 1. 设计原则

1. **清晰简约**：信息密度优先，去掉无意义的装饰、阴影与嵌套边框；一屏能看完的内容不拆成多屏。
2. **页面骨架唯一**：所有页面共用「顶栏标题 → 页内工具栏 → 内容区」的三段结构；内容区永远填满可用宽度，不设任意最大宽度。
3. **不该用卡片就不用**：列表、表格、设置项分组不逐行/逐项套卡片；卡片（`card()` / `section()`）只用于独立语义单元（概览指标、设置分区、详情区块）。
4. **图标优先**：工具类操作（刷新、删除、复制、展开、关闭等）优先用 `icons.rs` 中的图标按钮，文字按钮只用于主要动作与需要明确语义的操作（安装、保存、取消、确认）。
5. **标题不重复**：经典布局的顶栏（`lib.rs::topbar`）与桌面窗口标题栏已经展示页面标题与副标题，页内不再重复大标题；页内首行直接是工具栏。
6. **颜色只走 Token**：全部颜色来自 `theme()` 语义 Token 或 `Tone`，禁止颜色字面量；亮色/暗色主题必须同时成立。
7. **宽度自适应**：宽屏铺满、窄屏换行堆叠；禁止 `max_w(px(980/1180/1280/1360))` 这类把内容钉死造成右侧大片留白的写法。

---

## 2. Design Tokens

常量定义在 `ui_layout.rs` 顶部，页面层只能引用常量或遵循下表数值。

| Token | 值 | 用途 |
|---|---|---|
| `PAGE_PAD_X` | 16px | 页面内容区左右内边距 |
| `PAGE_PAD_Y` | 14px | 页面内容区上下内边距 |
| `PAGE_GAP` | 14px | 页面区块之间的垂直间距 |
| `SECTION_GAP` | 12px | 同一区块内元素间距 |
| `TITLE_SIZE` | 18px / Bold | 页头标题（仅在无顶栏标题的场景使用） |
| `SUBTITLE_SIZE` | 12px / muted | 副标题、说明文字 |
| `BODY_SIZE` | 12px | 表格数据、正文 |
| `CAPTION_SIZE` | 11px | 表头、辅助说明、分页统计 |
| `PANEL_RADIUS` | 8px | 面板、表格、按钮圆角 |
| `CONTROL_H` | 30px | 标准按钮 / 输入框高度 |
| `TABLE_HEAD_H` | 34px | 表格表头高度 |
| `TABLE_ROW_H` | 44px | 表格数据行最小高度 |
| `SIDE_NAV_W` | 208px | 左右分栏左侧导航宽度 |
| 弹窗 | 10px 圆角，`ModalFrame` | 统一遮罩 `foreground @ 0.32`、最大高 = 视口 − 32px |

字号层级：18（页头标题）/ 15（弹窗标题）/ 14（分组标题、图标按钮区域标题）/ 13（导航项、输入框文字）/ 12（正文、表格）/ 11（表头、辅助）/ 10.5（键值标签）。

颜色语义（`theme()`）：`background` 页面底、`card` 面板底、`border` 描边与分隔线、`foreground` 主文字、`muted_foreground` 次要文字、`primary` 强调 / 主按钮、`destructive` 危险、`accent` hover / 选中底色；状态色走 `Tone::{Success, Warning, Danger, Info, Muted}` + `status_badge` / `tone_dot`。

---

## 3. 页面骨架

```
页面容器（占满 page_area 剩余高度，独立滚动）
└─ page_shell(page_body(
     view().w_full().flex_col().gap(px(PAGE_GAP))
       ├─ 工具栏行：toolbar(左筛选, 右操作) / action_group()
       ├─ 提示条：error_state / inline_alert
       ├─ 内容：table_panel(...) 或 split_layout(...) 或 section(...)
       └─ 分页：pagination_bar(...)
   ))
```

### 3.1 原语清单

| 原语 | 签名要点 | 说明 |
|---|---|---|
| `page_shell(body)` | 返回 `View`，`flex_1 + w_full + min_h(0) + overflow_hidden + flex_col`，内部 `scroll()` 包裹 `page_body` | 普通滚动页面的根容器 |
| `page_body(body)` | `w_full + flex_col + gap(14) + px(16) + py(14)` | 页面内容列，**不设 `max_w`** |
| `page_header(title, subtitle, actions)` | 标题 18/Bold + 副标题 12/muted，右侧操作区 | 仅用于没有顶栏标题的场景（如嵌入视图） |
| `toolbar(left, right)` | 横向、可换行、`justify_between`、gap 10 | 页内工具栏行 |
| `action_group()` | 横向按钮组、gap 6、可换行 | 页头 / 工具栏右侧操作 |
| `chip_group()` | 横向筛选芯片组、gap 6 | 分类 / 状态筛选 |
| `form_grid()` + `form_cell(control)` | 字段自动分列，单字段最小宽 240px | 表单、主题卡片等自适应栅格 |
| `section(title, desc, children)` | 独立面板：14/Semibold 标题 + 可选说明 + 内容 | 设置分区、详情区块 |
| `split_layout(w, sidebar, content)` | 左固定宽导航（带右边框、独立滚动）+ 右 `flex_1` 填满 | 设置 / 详情类分栏页 |
| `split_content(body)` | 右栏滚动容器，内边距同 `page_body` | 分栏页右侧内容 |
| `side_nav_item(label, active, on_press)` / `side_nav_label` | 32px 高导航项，选中态强调底色 | 分栏页左侧分区切换 |
| `table_panel()` / `table_head()` / `table_row()` | 容器 / 34px 表头 / ≥44px 数据行 | 统一表格骨架 |
| `th(label)` / `td(value)` / `td_muted(value)` | 表头 11px muted / 数据 12px 主色 / 12px 次要色，均单行截断 | 表格文字 |
| `empty_state(title, desc, action)` | 居中空态：标题 + 可选说明 + 可选操作 | 空数据 |
| `loading_state(label)` | 居中次要文字 | 首次加载 |
| `error_state(message)` | 危险色提示条 | 请求失败 |
| `pagination_bar(summary, controls)` | 左统计文字 + 右分页控件 | 分页条 |

### 3.2 基础控件（`ui.rs`）

按钮：`button_primary(_state)`、`button_secondary(_state)`、`button_danger(_state)`、`button_danger_outline`、`icon_button` / `icon_button_danger` / `icon_button_core`、`label_button`、`filter_chip`。

输入：`text_field`、`password_field`、`field_group(label, control, hint)`。

展示：`status_badge(label, tone)`、`tone_dot`、`kv_row`、`inline_alert`、`card()`（仅在允许场景使用）。

弹窗：统一 `modal_frame(ModalFrame::new(title, width, on_close, body).height(h).subtitle(..).footer(..))`；宽度与高度按视口钳制，正文自带滚动，Esc / 遮罩 / 关闭按钮统一走 `on_close`；有 `footer` 时不再自动追加底部关闭按钮，禁止同时出现两个「关闭」。

图标：只使用 `icons.rs::Icon` 枚举，尺寸 15~16px（`ui_icon(icon, size)` / `icon(icon)`），不引入外部图标字体或图片。

---

## 4. 页面类型模板

### 4.1 表格 / 列表页（应用中心、审计日志、进程、端口、Docker 列表等）

```rust
page_shell(
    view().w_full().min_w(px(0.0)).flex_col().gap(px(12.0))
        .child(toolbar(
            chip_group().children(filters),
            action_group().child(refresh_button),
        ))
        .child(when(show_error, || error_state(msg)))
        .child(
            table_panel()
                .child(table_head()
                    .child(view().w(px(148.0)).flex_none().child(th("时间")))
                    .child(view().flex_1().min_w(px(120.0)).child(th("目标"))))
                .child(when(is_empty, || empty_state("暂无数据", None, None)))
                .child(each(items, key, |item, _| row(item))),
        )
        .child(pagination_bar(summary, controls)),
)
```

行内规则：
- 列宽固定值放 `view().w(px(N)).flex_none()`；弹性列放 `view().flex_1().min_w(px(MIN))`。
- 单元格文字一律用 `td` / `td_muted`（自动 `truncate`）；状态列用 `status_badge`。
- 操作列固定宽度、右对齐，按钮用 `button_secondary_state` 或 `icon_button`。
- 行高 ≥ 44px，靠 `table_row()` 保证，不手写 `py(px(12))` 撑高行。

### 4.2 分栏页（设置、详情类）

```rust
split_layout(
    SIDE_NAV_W,
    view().w_full().flex_col().gap(px(2.0))
        .child(side_nav_item("外观主题", move || tab.get() == 0, move || tab.set(0)))
        .child(side_nav_item("运行配置", move || tab.get() == 1, move || tab.set(1))),
    split_content(dynamic(move || match tab.get() {
        0 => appearance_card().into_element(),
        _ => runtime_card().into_element(),
    })),
)
```

- 左侧导航固定 208px，自身可滚动；右侧内容 `flex_1` 填满剩余宽度并独立滚动。
- 右侧每次只显示一个分区；表单字段用 `form_grid() + form_cell(...)` 横向铺开，不写 `max_w(px(420/480))` 把表单挤在左边。
- 页面根直接返回 `split_layout(...)`，不要再包 `page_shell`。

### 4.3 概览 / 指标页

- 使用 `page_shell(page_body(...))`，内部用 `card()` 承载指标（指标卡是允许用卡片的场景）。
- 宽屏双列 / 多列用 `flex_row + flex_wrap + flex_1 + min_w` 自适应，不写死列宽。

### 4.4 弹窗

- 全部走 `modal_frame`；详情 / 计划类固定高度 800×540（矮视口自动收缩），左侧标签切换 + 右侧滚动。
- 标题 15/Semibold，副标题 12/muted；底部操作区右对齐，主按钮在右。
- 提交中禁用关闭与重复提交。

---

## 5. 边缘情况处理

| 场景 | 规则 |
|---|---|
| 长文本 / 路径 / JSON | `td` / `td_muted` 单行截断；完整内容放 `kv_row`、`tooltip` 或详情弹窗 |
| 宽屏（≥1440px） | 内容区铺满，不做居中限宽；多列栅格自动拉伸 |
| 窄屏 / 分屏（<680px 或半屏） | 工具栏 `flex_wrap` 自动换行；分栏页右栏最小宽不足时保持横向滚动或由页面降级为单列（`window().width` 判断） |
| 内容超出视口 | 只有 `page_shell` / `split_content` / 弹窗正文滚动，禁止嵌套多层滚动容器 |
| 空数据 | 表格内嵌 `empty_state`，文案说明原因与下一步操作 |
| 首次加载 | `loading_state`，不显示空白页面 |
| 请求失败 | `error_state`（危险色提示条）+ 重试按钮（`common.retry` / `common.refresh`） |
| 分页越界 | 刷新后把页码钳制到 `[1, total_pages]`（参考 `apps_ui::page_bounds`） |
| 破坏性操作 | `button_danger` / `button_danger_outline` + 二次确认弹窗，确认按钮文案写明动作 |
| 禁用态 | 用 `*_state` 系列按钮的 `disabled` 闭包 + `opacity 0.5`，不要隐藏按钮 |
| 弹窗矮视口 | `ModalFrame` 高度钳制到 `视口 − 32px`，最小 240px；正文滚动，底部操作区固定 |
| 键盘 | 弹窗 Esc 关闭；表单回车提交（`on_submit`）；文件页快捷键沿用 `files_ui` |
| 暗色主题 | 只使用 `theme()` Token；半透明底色用 Token `.opacity(..)`，不写 `rgba` |
| 图标无文字 | `icon_button*` 必须传 `accessibility_label` |

---

## 6. 新增模块 / 插件 UI 接入流程

1. **选模板**：表格页 → §4.1；设置/详情 → §4.2；指标概览 → §4.3；弹窗 → §4.4。
2. **写骨架**：根容器只用 `page_shell(page_body(...))` 或 `split_layout(...)`；页内首行是 `toolbar`，不写页面大标题。
3. **选组件**：优先复用 `ui.rs` 与 `ui_layout.rs` 的现成原语；缺组件先补到 `ui_layout.rs` 并写测试，再在页面使用。
4. **文案**：全部走 `nsh_core::t!`，在 `crates/zaook-web/locales/zh-CN.yml` 对应段落补键。
5. **状态**：至少实现 加载 / 空 / 错误 / 正常 四态。
6. **插件界面**（`plugin_ui` 宿主渲染，见 `docs/plugin-spec.md`）：沿用同一套 Token 与骨架，由宿主统一包 `page_shell`，插件只提供内容区块，不自定义颜色、不写 `max_w`、不自带页头。
7. **自检**：按 §7 清单逐项勾选后提交。

---

## 7. PR 审查清单

- [ ] 页面根是 `page_shell(page_body(..))` 或 `split_layout(..)`，没有手写 `scroll().flex_1()...px(16).py(14)` 骨架
- [ ] 没有 `max_w(px(980/1180/1280/1360))` 之类的内容限宽
- [ ] 页内没有重复的大标题（标题由顶栏 / 桌面窗口标题栏承担）
- [ ] 列表 / 表格没有逐行套 `card()`；表格使用 `table_panel/table_head/table_row/th/td`
- [ ] 工具栏使用 `toolbar(...)` + `action_group()` / `chip_group()`
- [ ] 空态 / 加载态 / 错误态使用 `empty_state` / `loading_state` / `error_state`
- [ ] 弹窗使用 `modal_frame`，只有一个关闭入口
- [ ] 颜色全部来自 `theme()` / `Tone`，暗色主题正常
- [ ] 所有文案走 i18n，`zh-CN.yml` 已补键
- [ ] 新增原语有单元测试；`cargo fmt --check`、`cargo clippy -p zaook-web --target wasm32-unknown-unknown -- -D warnings`、`cargo test -p zaook-web --lib --offline` 全绿
- [ ] 未修改 `crates/zaook-web/src/files_ui/**`

---

## 8. 迁移对照表（0.1.0 基线）

| 页面 / 文件 | 改造前 | 改造后 |
|---|---|---|
| 审计日志 `pages.rs::audit_logs_page` | `max_w(1280)` 留白；每条记录 3 行堆叠卡片式；手写空态 / 分页 | `page_shell` 全宽表格（时间/动作/操作者/IP/目标/详情/结果/耗时 8 列），`table_panel + table_head + table_row`，`toolbar + chip_group + action_group`，`empty_state / loading_state / error_state / pagination_bar` |
| 设置 `pages.rs::settings_page` | 单列 `max_w(980)` 堆叠 7 张卡片，右侧大片空白；密码表单 `max_w(420)`、TOTP `max_w(480)` | `split_layout(208)` 左侧 7 个分区导航 + 右侧 `split_content` 单分区全宽展示；主题卡片与密码字段用 `form_grid + form_cell` 自适应分列 |
| 应用中心 `apps_ui.rs::apps_page` | 页内重复「应用中心」标题（16/Semibold） | 去掉重复标题，顶部 `toolbar` 右侧刷新；`page_shell` 骨架 |
| 模块 `modules_ui.rs::modules_page` | `max_w(1180)` 留白；页内重复标题 18/Semibold | 去掉 `max_w` 与重复标题，`page_shell` + `toolbar` |
| 系统运维 / 计划任务 `ops_ui.rs` | 自写 `page_header`（18/Bold）；`scroll().child(view()...)` | `page_shell` 骨架；页内工具栏行（标签 / 刷新 / 新增），标题交给顶栏 |
| 进程 `process_ui.rs::process_page` | 自写 `page_header` 重复标题 | 同上，标签切换放入页内工具栏 |
| Docker `docker_ui.rs` | `max_w(1360)` 留白 | 移除限宽，全宽铺满 |
| 网络 `network_ui.rs` | `max_w(1360)` 留白 | 移除限宽，全宽铺满 |
| 概览 `pages.rs::overview_page`、监控 `monitor.rs` | 已是全宽 16/14 内边距 | 保持，后续新增区块按本规范 |
