# PixelPerch Genie · Windows x64

基于 PixelPerch 1.4.2 的实验分支。下载上游 README 中的官方安装包会得到原版。

## 试用

1. 在托盘菜单退出正在运行的 PixelPerch。原版和本版共用单实例锁。
2. 解压整个便携包，运行其中的 pixelperch.exe。保留旁边的 data 文件夹。
3. 在底部 Dock 点击一个已固定、尚未运行的应用。启动时会展开一张半透明的弧形薄片。应用窗口此时尚未创建，薄片的终点是预设位置。
4. 让一个普通单窗口应用处于前台，再点它的 Dock 图标缩小，再点一次还原。窗口下沿先向图标收拢，画面跟着弯曲。再次点击时反向展开。试用时可将任务栏动画速度调慢。

仅针对底部 Dock 操作。标题栏按钮、键盘切换和桌面快捷方式仍由系统处理。Windows 动画效果关闭时跳过。全屏、部分特殊窗口或无法提供预览的应用可能只显示系统动画。系统原生动画仍可能出现。程序只在内存中缓存最近一次从 Dock 收起的窗口画面，60 秒内可用于反向展开。还原、被下一张替换或到期后的时钟检查会清除缓存，程序不会把画面写入文件。没有可用画面时使用弯曲轮廓裁剪实时缩略图，内部内容不会完全变形。

## 恢复原版

在托盘菜单退出此版本，再运行原来的 pixelperch.exe。两个便携目录独立保存设置。不要把测试版覆盖到原版目录。此版本没有独立更新通道，接受上游更新会换回原版。

## Build

Use the upstream Rust MSVC toolchain and run `cargo build --release --locked`. Copy the executable into an empty folder. In data/config.toml set the following.

```toml
[taskbar]
enabled = true
shape = "island"
edge = "bottom"
autohide = false
zoom = true
```

Run `cargo test taskbar::` for the ordinary tests. On an interactive desktop, `cargo test taskbar::genie:: -- --include-ignored --test-threads=1` also exercises DWM with a disposable window.
