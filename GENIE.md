# PixelPerch Genie · Windows x64

基于 PixelPerch 1.4.2 的实验分支。下载上游 README 中的官方安装包会得到原版。

## 试用

1. 在托盘菜单退出正在运行的 PixelPerch。原版和本版共用单实例锁。
2. 解压整个便携包，运行其中的 pixelperch.exe。保留旁边的 data 文件夹。
3. 在底部 Dock 点击一个已固定、尚未运行的应用。启动时会展开一张半透明的弧形薄片。应用窗口此时尚未创建，薄片的终点是预设位置。
4. 让一个普通单窗口应用处于前台，再点它的 Dock 图标缩小，再点一次还原。窗口画面沿用初版的弯曲轨迹，由 Direct3D 11 逐像素绘制，以四个子像素采样点和柔化边缘抗锯齿。默认展开 360 毫秒，收回 290 毫秒。试用时可将任务栏动画速度调慢。

仅针对底部 Dock 操作。标题栏按钮、键盘切换和桌面快捷方式仍由系统处理。Windows 动画效果关闭时跳过。全屏、部分特殊窗口或无法提供预览的应用可能只显示系统动画。系统原生动画仍可能出现。从 Dock 收起时只在内存保留最近一扇窗口的画面，供 60 秒内反向展开，不写入文件。展开后、下次收起或过期后的时钟检查会释放缓存。对 Chromium 类窗口优先请求完整画面，最多等待 45 毫秒。没有可用画面或缓存过期时使用弯曲薄片，显卡不支持时使用系统动画。设置进程环境变量 PIXELPERCH_GENIE_DIAGNOSTICS 后，data/genie-path.txt 仅记录最近一次效果类型（texture、sheet 或 native）。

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
