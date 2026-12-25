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
| [控件目录](http://127.0.0.1:5173/?view=controls&theme=light) | 昼夜主题、选择行、按钮状态、文本框与可搜索的图标目录 |
| [设置](http://127.0.0.1:5173/?view=system&theme=dark) | 多级返回、搜索、焦点和滚动位置 |
| [存储](http://127.0.0.1:5173/?view=storage&theme=dark) | 用量、分类选择、清理确认、目录迁移入口 |
| [聊天外观](http://127.0.0.1:5173/?view=appearance&theme=light) | 字号预览和减少动效 |
| [快捷键](http://127.0.0.1:5173/?view=shortcuts&theme=dark) | 按系统和发送偏好显示按键 |
| [个人资料](http://127.0.0.1:5173/?view=profile-edit&theme=dark) · [联系人](http://127.0.0.1:5173/?view=contacts&theme=light) · [群组](http://127.0.0.1:5173/?view=group&theme=dark) | 表单、长列表和侧面板 |

这些入口仅在开发模式生效。主题参数会更新本机的显示偏好。生产构建用 `pnpm build`，产物在 `dist/`。运行 `pnpm check` 和 `pnpm test` 分别检查类型、交互及布局约束。

## 代码边界

- 从 [设计变量](src/styles/tokens.css) 到 [基础控件](src/ui/ayu/index.tsx)、[设置行](src/ui/ayu/Rows.tsx) 和 [弹窗](src/ui/Dialog.tsx) 逐层组合。对需要用户决定的操作调用 [useConfirm](src/ui/ayu/Confirmation.tsx)。业务页面的文案放入 [英文词表](src/i18n/en.ts)。
- [App](src/App.tsx) 接收 `api` 和可选的 `store`。在 [适配层](src/api/index.ts) 选择浏览器模拟实现或 Tauri 绑定。新增服务先给 [模拟实现](src/api/mock/index.ts) 和测试提供等价行为。生成文件 `src/api/gen.ts` 随前端分发，独立构建无需重新生成。
- 单独移植时保留 `src/`、`index.html`、`package.json`、`pnpm-lock.yaml`、`.node-version`、`tsconfig.json` 和 `vite.config.ts`。正式发布还需附带仓库根目录的 Apache-2.0 许可和 docs 下的 Lucide 许可，复核依赖声明、项目名称和链接。排除本地配置、构建目录和真实用户数据。
