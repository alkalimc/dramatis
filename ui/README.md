# Dramatis UI

React 和 TypeScript 桌面聊天前端。浏览器模式使用内存里的虚构人物与会话，刷新后消息恢复初始状态。主题、字号和部分操作偏好会保存在本机。无需 Rust、模型服务、账户或语料包。

## 独立启动

使用与 `.node-version` 匹配的 Node 和 `package.json` 指定的 pnpm。在本目录运行以下命令。

```sh
pnpm install --frozen-lockfile
pnpm dev
```

打开 [收藏夹](http://127.0.0.1:5173/?view=favorites&theme=dark)，可直接拖一张 PNG 到聊天区，添加说明并发送。浏览器演示只写入模拟会话。开发服务器固定使用本机 5173 端口。

| 开发入口 | 可以检查的内容 |
| --- | --- |
| [消息引用](http://127.0.0.1:5173/?view=direct&theme=dark) | 左滑回复、键盘切换引用、原消息定位 |
| [消息来源](http://127.0.0.1:5173/?view=sources&theme=dark) | 展开引用、原始版本、逐层 Esc 返回 |
| [模拟文件上传](http://127.0.0.1:5173/?view=favorites&documents=1) | 拖入 TXT 或 PDF，查看进度、中断与重试。只模拟文件名和说明 |
| [控件目录](http://127.0.0.1:5173/?view=controls&theme=light) | 昼夜主题、选择行、按钮状态、文本框与可搜索的图标目录 |
| [模拟解锁](http://127.0.0.1:5173/?locked=1&view=unlock&theme=dark) | 浮动标签、错误提示、焦点恢复和返回存档选择器。只用测试数据 |
| [设置](http://127.0.0.1:5173/?view=system&theme=dark) | 多级返回、搜索、焦点和滚动位置 |
| [存储](http://127.0.0.1:5173/?view=storage&theme=dark) | 用量、分类选择、清理确认、目录迁移入口 |
| [聊天外观](http://127.0.0.1:5173/?view=appearance&theme=light) | 字号预览和减少动效 |
| [快捷键](http://127.0.0.1:5173/?view=shortcuts&theme=dark) | 按系统和发送偏好显示按键 |
| [个人资料](http://127.0.0.1:5173/?view=profile-edit&theme=dark) · [联系人](http://127.0.0.1:5173/?view=contacts&theme=light) · [群组](http://127.0.0.1:5173/?view=group&theme=dark) | 表单、长列表和侧面板 |

这些入口仅在开发模式生效。主应用的主题参数会更新本机的显示偏好。控件目录只改变当前页面的预览。生产构建用 `pnpm build`，产物在 `dist/`。运行 `pnpm check` 和 `pnpm test` 分别检查类型、交互及布局约束。

## 代码边界

- 从 [设计变量](src/styles/tokens.css) 到 [基础控件](src/ui/ayu/index.tsx)、[设置行](src/ui/ayu/Rows.tsx) 和 [弹窗](src/ui/Dialog.tsx) 逐层组合。对需要用户决定的操作调用 [useConfirm](src/ui/ayu/Confirmation.tsx)。业务页面的文案放入 [英文词表](src/i18n/en.ts)。
- [App](src/App.tsx) 接收 `api` 和可选的 `store`。在 [适配层](src/api/index.ts) 选择浏览器模拟实现或 Tauri 绑定。新增服务先给 [模拟实现](src/api/mock/index.ts) 和测试提供等价行为。生成文件 `src/api/gen.ts` 随前端分发，独立构建无需重新生成。
- 单独移植时保留 `src/`、`index.html`、`package.json`、`pnpm-lock.yaml`、`.node-version`、`tsconfig.json` 和 `vite.config.ts`。正式发布还需附带仓库根目录的 Apache-2.0 许可和 docs 下的 Lucide 许可，复核依赖声明、项目名称和链接。排除本地配置、构建目录和真实用户数据。

## 用一份配置创建前端

先看[可运行的示例](src/Gallery.tsx)和[预览](http://127.0.0.1:5173/?view=controls&theme=dark)。修改示例时，保留现有入口的 CSS 导入。以下代码可以直接作为 `src/Gallery.tsx` 使用。它只依赖 React 和本地控件，不需要挂载存档或消息服务。

```tsx
import { useState } from "react";
import { Workspace, type PanelPages } from "./ui/ayu";

export default function Gallery() {
  const [notify, setNotify] = useState(true);
  const pages: PanelPages<"alerts"> = {
    root: { title: "Preferences", sections: [{ rows: ["alerts"] }] },
    alerts: {
      title: "Notifications", icon: "bell",
      sections: [{ rows: [
        { kind: "toggle", label: "Messages", checked: notify, onChange: setNotify },
        { kind: "info", label: "Delivery", value: notify ? "On" : "Off" },
      ] }],
    },
  };
  return <Workspace title="Demo" tabs={[
    { id: "settings", title: "Settings", icon: "system", pages },
    { id: "about", title: "About", icon: "info",
      pages: { root: { title: "About", sections: [
        { rows: [{ kind: "info", label: "Version", value: "1.0" }] },
      ] } } },
  ]} />;
}
```

| 需要实现的效果 | 开发者提供的内容 |
| --- | --- |
| 响应式导航 | `Workspace` 的有序 `tabs`，每项提供唯一 id、标题、图标、可选角标 count 和 pages 或自定义 content |
| 多级菜单 | 以 root 为首页。分组的 rows 中写目标页键名，控件自动生成跳转行并推导返回路径。每个子页只挂一个父级 |
| 常规控件 | rows 中直接写 [RowProps](src/ui/ayu/Rows.tsx)。单选分组用 title 和 options，控件生成组名。状态、保存和失败处理由业务层负责 |
| 自定义交互 | content 可插入任意 React 组件。通过自定义内容进入子页时，用 parent 指定需保留在后台的父页。onOpen 可将入口交给外部动作 |
| 现有应用集成 | 单独使用 Navigation 或 Panel。传入 onClose 以弹窗展示 Panel，省略时嵌入当前布局。传入 page 和 onNavigate 接管路由，传入 search 开启标题搜索，labels 提供本地化控件文案 |

Dramatis 的主导航使用 [frontend.config.ts](src/frontend.config.ts)，设置使用 [Settings.tsx](src/screens/Settings.tsx)。聊天、存储图表、模型编辑器等复杂区块继续由专用组件处理。上述配置是编译期的 TypeScript 数据，可以使用回调和 JSX，不涉及运行时脚本解析。控件仍位于本项目内，尚未发布为独立包。

## 组合页面

同一个交互在不同页面出现时，优先复用已有组件。页面传入内容和回调，控件负责布局、焦点和反馈。

| 需要实现的内容 | 复用方式 |
| --- | --- |
| 表单和弹窗 | 从 [Ayu 控件入口](src/ui/ayu/index.tsx) 引入 `ActionRow` 组合操作按钮，次要操作在前，主操作在后。用 `FieldNotice` 显示提示，需要即时播报时传 `urgent` |
| 聊天与搜索 | [ChatHeading 和 SearchResult](src/screens/ChatList.tsx) 统一标题、时间、作者头像和高亮摘要。全局搜索可以额外传入群名 |
| 引用和预览 | [QuoteBlock](src/screens/Message.tsx) 同时接受原消息和引用快照。它与聊天列表共用 [previewOf](src/lib/chats.ts)，引用模式只取首行 |
| 消息菜单 | 在 [frontend.config.ts](src/frontend.config.ts) 的 `messageMenu` 调整已有命令的顺序和显示。右键和 Shift+F10 共用菜单，独立快捷键仍然有效 |

## 回复消息

在[私聊预览](http://127.0.0.1:5173/?view=direct&theme=dark)里先写一段草稿，再试以下操作。选择引用会保留草稿，焦点回到输入框。

- **鼠标** 从气泡留白或时间向左拖。正文默认支持选字，按住 Option 或 Alt 可直接拖正文。
- **触屏和触控板** 在消息上向左滑，回复图标亮起后松开。拖回可取消。触控板允许途中短暂停顿。
- **键盘** 在输入框按 ⌘↑ 或 ⌘↓，其他系统用 Ctrl + ↑ 或 ↓，在已加载且有内容的消息间切换。越过最新消息或按 Esc 退出引用。
- **定位** 点击引用摘要跳回原消息。连续切换时只有当前目标高亮。

手势参数、联调步骤和普通文件上传接口见[前后端交接文档](../docs/chat-ui-handoff.md)。
