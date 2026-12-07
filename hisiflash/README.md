# hisiflash

`hisiflash` 是 `hisiflash` 工作区中的核心库 crate，提供 HiSilicon 芯片烧录所需的协议实现、端口抽象、设备发现、镜像解析与芯片能力封装。

> ⚠️ 当前版本尚未达到 v1.0.0，对外 API 仍可能调整，暂不承诺接口稳定性。

## 定位

- 提供可复用的 Rust API（供 CLI 或其他上层工具调用）
- 负责底层通信与烧录流程能力，不直接承担命令行交互
- 以数据驱动的 `ChipProfile` 区分具体产品、协议后端、能力可用性与验证级别

## 核心能力

- SEBOOT 协议通信（命令帧、严格 ACK/CRC 处理、WS63 `UploadData`）
- YMODEM 发送与流式接收；发送端可选 1024/2048/4096/8192 字节数据包，接收端固定 YMODEM-1K
- FWPKG 解析和分区命令规划，支持 `Normal`、`EraseAll`、`NoErase`、`Maintenance` 四种擦除模式
- OTP/eFuse 写入默认关闭，调用方必须通过 `FlashOptions::allow_irreversible` 显式授权
- 有界 Flash readback API，校验零长度和 32 位地址溢出
- 串口/端口抽象（native + wasm 实验支持）
- 设备发现与常见 USB 转串口芯片识别
- 芯片 profile/家族抽象（`ChipProfile` / `ChipFamily` / `Flasher`）
- 可取消操作模型（`CancelContext`）

## 目标能力与验证边界

| Profile | 串口 | Readback | USB DFU | `serial_validation` |
|---|---|---|---|---|
| `ws63` | WS63 SEBOOT 可用 | 可用 | 不可用 | `ProtocolTested` |
| `ws53`, `hi2113`, `hi2131`, `hi2131c`, `hi3322`/`3322`, `hi3372`, `nb17`, `nb17e`, `nb18`, `socmn2`, `sw21` | 共享 WS63 SEBOOT | 不可用 | 不可用 | `Configured` |
| `bs20`, `bs20c`, `bs20h`, `bs2x`, `bs21`, `bs21a`, `bs21e`, `bs22`, `bs26`, `bs27a` | 共享 WS63 SEBOOT | 不可用 | 不可用 | `Configured` |
| `bs25` | 不可用；需要尚未实现的 TypeSix 后端 | 不可用 | 不可用 | `Configured` |

`ProtocolTested` 只表示主机侧协议行为有自动化测试覆盖，不表示真实芯片 HIL 验证。`Configured` 只表示 profile 数据已登记。`SW39` 与 `generic/auto` 是兼容占位，不提供可选后端。USB 串口枚举/VID-PID 分类不等于 USB DFU；当前所有 profile 的 `usb_dfu_availability` 都是 `Unavailable`。

具体产品名（如 `bs21`、`hi3322` 或其别名 `3322`）必须通过 `find_chip_profile` 解析；`ChipFamily::from_name` 只接受旧版宽泛 family 名称，不会把具体产品静默降维并丢失 AT reset 元数据。

## 运行时控制

`FlashOptions` 集中承载以下会话选项：

- `erase_mode`：`Normal` / `EraseAll` / `NoErase` / `Maintenance`
- `packet_size`：仅接受 1024、2048、4096、8192；默认 1024
- `control_interval`：1–30 ms；默认 10 ms
- `before_reset`：`Auto` / `Always` / `Never`
- `verify_fwpkg_crc`：默认 `true`，在 LoaderBoot 传输前校验包头/分区表 CRC
- `allow_irreversible`：默认 `false`

`Auto` 保留 profile 配置的 AT reset；`Always` 要求 profile 必须有安全的 AT 命令；`Never` 禁用握手前 AT reset。烧录完成后的 SEBOOT reset 由上层工作流单独决定，不属于 `before_reset`。只有明确接受未校验包的调用方才应关闭 `verify_fwpkg_crc`；CLI 的 `--skip-verify` 会同步设置该选项。

## 功能特性（Cargo Features）

- `native`（默认）：Linux / macOS / Windows 原生串口支持
- `wasm`：WASM / Web Serial（实验性）
- `serde`：为部分类型提供序列化支持

## 安装与依赖

在你的项目中添加：

或在同一 workspace 内通过 path 依赖：

- crates.io：`hisiflash`
- workspace path：`hisiflash = { path = "../hisiflash" }`

## 取消机制（CancelContext）

长耗时操作（如烧录、擦除）可通过 `CancelContext` 实现可中断：

- CLI 场景：可使用 `cancel_context_from_global()` 绑定全局中断标记
- 嵌入场景：可传入自定义 checker 闭包，按业务逻辑中断

## 模块结构（简要）

- `protocol`：SEBOOT、YMODEM、CRC
- `image`：FWPKG 解析
- `target`：芯片抽象与实现
- `port`：端口 trait 与平台实现
- `device`：设备与接口识别
- `host`：主机侧发现与辅助能力
- `monitor`：监控输出处理工具

## 开发

在仓库根目录执行：

- `cargo check --all-targets`
- `cargo test`
- `cargo clippy --all-targets --all-features -- -D warnings`
- `cargo fmt --all`

更多背景见仓库根文档：

- `docs/ARCHITECTURE.md`
- `docs/protocols/PROTOCOL.md`
- 根 `README.md`
