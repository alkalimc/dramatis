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

### 引用交互

消息气泡支持触屏左滑、触控板水平滑动和鼠标向左拖动。鼠标从气泡留白或时间开始拖动，正文默认用于选字，按住 Alt 或 Option 可直接拖正文。达到 64 像素后松手引用，拖回或按 Esc 取消。输入框内用 ⌘↑ / ↓（其他系统 Ctrl + ↑ / ↓）沿已加载的消息选择引用，按 Esc 退出。点击引用可定位原消息。消息气泡和输入框共同使用 QuoteBlock。
