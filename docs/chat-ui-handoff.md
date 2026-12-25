# 会话前端与后端交接

## 当前可用范围

运行 `cd ui && pnpm dev`，访问 [模拟私聊](http://127.0.0.1:5173/?view=direct&theme=dark)。浏览器使用内置演示数据。桌面壳的最小宽度从 720 调整为 420，默认大小仍为 1100 × 760。没有新增必需的 Rust 命令。

本机 AyuGram 深色空会话窗口采用 2 倍屏，以下为逻辑像素近似值。只记录布局，未导入用户的头像、会话或数据。分组栏约 79，顶部约 59，搜索框高 38，会话行高 68，头像直径 51。

| 观察宽度 | AyuGram 列表 | Dramatis 的处理 |
| --- | --- | --- |
| 1280、967 | 列表都约 286 | 默认宽度 286，靠近 760 时缩至约 225，为对话留空间 |
| 640 | 分组栏旁显示完整列表 | 521–760 打开对话后保留头像快捷栏，点放大镜或分组展开完整列表 |
| 420 | 搜索下方是横向分组 | ≤520 使用横向滚动导航，列表与对话轮换，标题左侧返回 |

断点是本项目的设计选择。资料栏以剩余内容宽度为准，超过 50rem 时并排，否则覆盖，34rem 以内占满内容区。布局见 `ui/src/styles/layout.css`、`ui/src/lib/breakpoints.ts`。主题切换沿用现有设置。新文案键为 `nav.direct`、`nav.group`，语料包可分别提供“私聊”和“群组”，缺省使用英文。

## 数据与事件

- `channels()` 返回的 `ChannelSummary.kind` 和 `archived` 已足够计算分组。私聊和群组排除归档，全部入口的未读数包含归档。分组角标统计有未读的会话数，单行角标统计消息数，归档入口显示会话总数。置顶继续使用现有偏好。
- `ui/src/store/state.ts` 的 `visibleChannel` 区分当前选择与实际显示。紧凑列表或会话搜索覆盖对话时，收到 `messageAdded` 仍更新历史和未读。恢复会话后按最后可见会话的已加载末条消息调用 `markRead`。后端应允许相同游标重复提交，旧游标不能回退。
- 全局查找使用 `searchMessages(query)`，会话内查找只扫描已加载消息。列表仍按会话调用 `history(channel, before, limit)` 获取预览。头像继续调用现有媒体接口，缺图时按 ID 稳定着色。

## 可选后端工作

以下为建议契约，当前前端没有调用这些命令。按实际会话规模决定是否实现。

1. 大型存档可提供 `channel_previews(ids: ChannelId[]) -> Vec<ChannelPreview>`。每项含 `channel`、`latest: Option<Message>`，空会话返回空值。沿用现有访问权限、删除和场景标记规则。前端在 `screens/ChatList.tsx` 替换逐会话预加载，把摘要单独缓存，不要将单条摘要当成已加载的历史页。收到新消息、编辑、删除或切换存档时更新或失效。
2. 若需定位早于已加载页的搜索结果，可增加 `history_around(channel, message_id, limit)`，返回按时间升序的消息和两端分页游标。先校验目标属于当前存档与会话，已删除时返回明确的未找到错误。前端合并后再调用 `lib/jump.ts`，避免错误地标记中间缺页为已读。
3. 在 Rust 侧定义命令并按 [开发说明](development.md) 重新生成绑定，同步 `ui/src/api/mock`。旧版本保留现有历史分页路径，勿手改生成文件。

## 联调验收

在窄窗口打开私聊，输入草稿后返回列表。由测试端注入一条对方消息，检查未读增加，重新进入时草稿仍在且已读游标前进。切换归档、群组与全局搜索，再放宽窗口，检查当前选中项和分组。使用超过 50 条历史的会话单独检查跨页定位。桌面端还需检查 420 × 480 下的原生文件选择、输入法和资料面板。

## Ayu 控件与页面维护

设置、个人资料、联系人、建群、转发、角色和世界页面从同一套基础控件组合。设置搜索按当前界面语言匹配页面名称，包含二级入口，Esc 先退出搜索。语料包可补充 `settings.search` 和 `settings.search.empty`，建议使用“搜索设置”和“没有匹配的设置”。搜索不调用模型或后端。

| 层次 | 入口 | 修改位置和用途 |
| --- | --- | --- |
| 设计变量 | [tokens.css](../ui/src/styles/tokens.css) | 基准单位默认为 4 px。普通按钮 36，图标按钮 40，设置行至少 44，会话行 68。标准卡宽 432，左右留白 24，窄屏留白 16。日夜主题共享尺寸 |
| 基础控件 | [ui/ayu](../ui/src/ui/ayu/index.tsx) | Button、IconButton、Switch、SearchField。Button 默认不提交表单，提交动作显式传入 type。图标按钮使用本地化 label 生成提示和可访问名称 |
| 组合控件 | [Rows.tsx](../ui/src/ui/ayu/Rows.tsx) | Section、Row、Choices、Field、FieldPair。设置行和个人资料行共享图标列、文字列与右侧控件。双列输入仅在外层加一次留白，选择行的点击区域可延伸到卡片边缘 |
| 页面容器 | [Page.tsx](../ui/src/ui/ayu/Page.tsx) 和 Card、CardBar | 长列表和多级设置用 panel，由内部内容滚动。短表单用 content，按内容增长。Page 负责整页滚动和回到顶部 |
| 图形 | [Icon.tsx](../ui/src/ui/Icon.tsx) | 在语义名称表选择 Lucide 图标，统一 24 × 24 画布。动态存储图表保留数据绘制。[图标许可](lucide-LICENSE.txt) |

控件布局见 [ayu.css](../ui/src/styles/ayu.css)。新增设置页时优先组合现有 Row 和 Field；需要新的交互类型时，在控件层处理键盘、焦点和禁用态，再供页面使用。修改设计变量后运行 `cd ui && pnpm exec tsc --noEmit && pnpm exec vitest run`。重点检查 [控件行为](../ui/src/ui/ayu/controls.test.tsx)、[布局约束](../ui/src/styles/shell.test.ts) 和 [颜色对比](../ui/src/styles/contrast.test.ts)。

可分别打开 [设置](http://127.0.0.1:5173/?view=system&theme=dark)、[免打扰](http://127.0.0.1:5173/?view=settings-quiet&theme=dark)、[浅色联系人](http://127.0.0.1:5173/?view=contacts&theme=light)、[个人资料编辑](http://127.0.0.1:5173/?view=profile-edit&theme=dark) 和 [群资料](http://127.0.0.1:5173/?view=group&theme=dark)。这些入口仅在开发模式模拟数据下生效。

## 存储、操作与附件交接

[前端独立运行与控件目录](../ui/README.md)列出了可直接访问的演示页面。以下行为以本地存档为基础。

| AyuGram 中观察到的操作 | Dramatis 处理 | 仍需后端支持 |
| --- | --- | --- |
| 高级设置里分别管理网络、目录与缓存 | Advanced 下保留 Network 和 Data and storage，存储页里再进入 Storage folder。返回后保留勾选和滚动位置 | 现有命令足够。缓存上限沿用配置，界面只读 |
| 聊天字号、快捷键与动效 | Chat settings 下提供外观、夜间模式、输入、快捷键及通知。字号和减少动效写入本机 ui.appearance | 无 |
| 会话搜索、返回和确认 | Cmd 或 Ctrl 配合 F 查当前会话、K 查全部、逗号打开设置。Esc 先关最上层确认框、搜索或子页。确认框默认不聚焦危险操作 | 会话搜索目前限已加载历史，详见前面的分页建议 |
| 收藏夹选图和文件预览 | 图片支持说明、替换、取消、重试。选择和拖放先预览，粘贴图片显示可展开缩略图。取消保留文字 | 普通文件及按原文件发送需要 DocumentTransport |
| 自动下载、云端导出、通话及频道规则 | 当前数据保存在本地，没有对应的远程传输或通话模型，未加入空菜单 | 若引入远端媒体，先区分按需下载、本地缓存与永不自动清理的用户文件 |

### 现有命令

- `storageUsage()` 返回的 `total_kb` 是图表分母。只有 `clearable && kb > 0` 的类别可选，`clearStorage(kinds)` 必须重新检查白名单，返回清理后的用量。界面用勾选项清理前后的 KB 差显示释放量。失败保留原数据，可重试。目录变更继续使用 `homeLocation`、`chooseHomeFolder` 和 `setHomeLocation`，确认后才提交。
- `sendMessage(channel, text, image, replyTo)` 接收一张不超过 8 MiB 的 PNG、JPEG、GIF 或 WebP。前端检查文件头和字节数，后端仍需独立校验。文件内容只在当前会话的编辑器里暂存，切换会话后需重新选图。读取失败或发送失败不应清掉文字。浏览器演示不接入真实收藏夹。

### 普通文件适配

[DocumentTransport](../ui/src/api/index.ts) 是可选的前端接口。由宿主声明 `accept` 的精确 MIME 列表、`maxBytes` 和异步 `send(channel, file, caption, replyTo)`。成功返回消息 ID，通过现有消息事件更新列表，失败返回 ApiError。未提供适配器时仅开放图片。图片 MIME 在列表内且大小满足约束时才显示按文件发送选项。

生产接入还需扩展消息附件类型，区分图片和文档，文档含不透明文件标识、显示名、类型和字节数。实现受权限约束的读取与另存，禁止以显示名拼接路径。同步历史、引用、转发、收藏、删除和磁盘用量。大文件建议流式传输及取消，增加进度事件后再显示进度条。当前未实现文档收取、批量相册、图片编辑或断点续传。修改 Rust 契约后执行 `cd engine && cargo test -p dramatis --test bindings`，再更新模拟实现和测试。

### 验收边界

本机 AyuGram 收藏夹仅用测试 PNG 和 TXT 查看发送前行为并取消。浏览器模拟收藏夹实测选图、说明、发送和焦点恢复。拖入、拖离、粘贴、拒绝多文件和失败重试由 DOM 事件测试覆盖。桌面壳设置 `dragDropEnabled: false`，将文件拖放交给 HTML5 处理。仍需在 macOS Finder 和 Windows Explorer 上分别检查真实拖动、原生选择器取消和输入法候选状态。没有在真实存档执行清理或迁移。
