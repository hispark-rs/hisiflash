# hisiflash

一个跨平台的 HiSilicon 芯片烧录工具，使用 Rust 编写。灵感来自 [espflash](https://github.com/esp-rs/espflash) 和 [esptool](https://github.com/espressif/esptool)。

[![CI](https://github.com/hispark-rs/hisiflash/actions/workflows/ci.yml/badge.svg)](https://github.com/hispark-rs/hisiflash/actions/workflows/ci.yml)
[![Rust](https://img.shields.io/badge/rust-1.85%2B-orange.svg)](https://www.rust-lang.org/)
[![License](https://img.shields.io/badge/license-MIT%2FApache--2.0-blue.svg)](LICENSE)

## 特性

### 核心功能
- 🚀 **高性能**：原生 Rust 实现，启动快速
- 🔧 **跨平台**：支持 Linux、macOS、Windows
- 📦 **FWPKG 支持**：解析、CRC 校验，并将已知分区类型映射到明确的 SEBOOT 命令
- 🔄 **SEBOOT/YMODEM**：支持下载、WS63 有界读取，以及 1/2/4/8 KiB 发送包
- 🛡️ **安全默认值**：OTP/eFuse 写入需显式授权；读取只发布完整文件且不覆盖已有文件
- 🛠️ **库 + CLI**：既可作为库使用，也可作为命令行工具

### 智能检测
- 🔌 **USB 串口 VID/PID 自动检测**：识别 CH340/CP210x/FTDI/PL2303/HiSilicon 串口端点；这不代表支持 USB DFU
- 🎯 **交互式串口选择**：多串口时自动提示选择，已知设备高亮显示
- 💾 **串口记忆功能**：可保存常用串口到配置文件

### 用户体验
- 📊 **彩色进度条**：友好的烧录进度显示
- 🔇 **静默模式**：`-q/--quiet` 抑制非必要输出
- 📝 **分级详细模式**：`-v/-vv/-vvv` 三级调试输出
- 🤖 **非交互模式**：`--non-interactive` 支持 CI/CD 环境

### 配置与扩展
- ⚙️ **TOML 配置文件**：支持本地 (`hisiflash.toml`) 和全局 (`~/.config/hisiflash/`) 配置
- 🌍 **环境变量**：完整的环境变量支持 (HISIFLASH_PORT/BAUD/CHIP 等)
- 🐚 **Shell 补全**：支持 Bash/Zsh/Fish/PowerShell 自动补全
- 📡 **串口监控**：内置 `monitor` 命令查看设备输出

## 测试与验证文档

- 手工联测操作手册：`docs/testing/MANUAL_RUNBOOK.md`
- 手动测试清单：`docs/testing/MANUAL_CHECKLIST.md`
- 自动化测试说明：`docs/testing/AUTOMATED_TESTS.md`
- 发布前验证清单：`docs/testing/RELEASE_VALIDATION.md`

## 支持的芯片

| Profile | 串口后端 | 验证级别 | 串口读取 | USB DFU | 说明 |
|---|---|---|---|---|---|
| `ws63` | 可用：WS63 SEBOOT | `ProtocolTested` | 可用 | 不可用 | 已有主机侧协议自动化测试，尚未声明 HIL 通过 |
| `ws53`, `hi2113`, `hi2131`, `hi2131c`, `hi3322`/`3322`, `hi3372`, `nb17`, `nb17e`, `nb18`, `socmn2`, `sw21` | 可用：共享 WS63 SEBOOT | `Configured` | 不可用 | 不可用 | 已配置 profile，需逐型号硬件验证 |
| `bs20`, `bs20c`, `bs20h`, `bs2x`, `bs21`, `bs21a`, `bs21e`, `bs22`, `bs26`, `bs27a` | 可用：共享 WS63 SEBOOT | `Configured` | 不可用 | 不可用 | 已配置 profile，需逐型号硬件验证；默认传输波特率 460800 |
| `bs25` | **不可用：需要 TypeSix** | `Configured` | 不可用 | 不可用 | CLI 可识别该名称，但会在打开串口前明确报错 |

这里的 `ProtocolTested` 仅表示主机侧协议自动化测试通过，**不等于真实芯片硬件在环（HIL）验证**。`Configured` 仅表示 profile 参数已经登记。所有 profile 的 USB DFU 后端当前均不可用；USB 转串口设备识别与 USB DFU 是两种不同能力。

## 安装

### 使用 Cargo 安装（推荐）

```bash
# 从 crates.io 安装
cargo install hisiflash-cli

# 或使用 cargo-binstall 安装预编译二进制（更快）
cargo binstall hisiflash-cli
```

### 从 Git 仓库安装

```bash
# 安装最新 master 分支
cargo install --git https://github.com/hispark-rs/hisiflash

# 安装指定版本 tag
cargo install --git https://github.com/hispark-rs/hisiflash --tag xxx #请自行替换
```

### 从源码编译

```bash
# 克隆仓库
git clone https://github.com/hispark-rs/hisiflash.git
cd hisiflash

# 编译 release 版本
cargo build --release

# 安装到系统
cargo install --path hisiflash-cli
```

### 二进制下载

从 [Releases](https://github.com/hispark-rs/hisiflash/releases) 页面下载预编译的二进制文件。

### 安装 Shell 补全（可选）

安装后，生成 shell 补全脚本以获得更好的命令行体验：

```bash
# Bash
hisiflash completions bash >> ~/.bashrc

# Zsh (方式一：添加到 .zshrc)
hisiflash completions zsh >> ~/.zshrc

# Zsh (方式二：使用补全目录)
mkdir -p ~/.zfunc
hisiflash completions zsh > ~/.zfunc/_hisiflash
# 确保 ~/.zfunc 在 fpath 中，在 .zshrc 中添加: fpath=(~/.zfunc $fpath)

# Fish
mkdir -p ~/.config/fish/completions
hisiflash completions fish > ~/.config/fish/completions/hisiflash.fish

# PowerShell
hisiflash completions powershell >> $PROFILE
```

重新打开终端或执行 `source ~/.bashrc`（或对应的配置文件）使补全生效。

## 快速开始

### 列出可用串口

```bash
hisiflash list-ports
```

输出示例（自动识别设备类型）：
```
Available Serial Ports
  • /dev/ttyUSB0 [CH340/CH341] (1A86:7523) - USB Serial
→ Auto-detected: /dev/ttyUSB0
```

### 烧录 FWPKG 固件包

```bash
# 自动检测串口
hisiflash flash firmware.fwpkg

# 指定串口
hisiflash flash -p /dev/ttyUSB0 firmware.fwpkg
```

### 使用更高波特率

```bash
hisiflash flash -p /dev/ttyUSB0 -b 921600 firmware.fwpkg
```

### 指定芯片类型

```bash
# WS63 芯片
hisiflash -c ws63 flash firmware.fwpkg

# 具体产品 profile；这些 profile 当前仍需逐型号硬件验证
hisiflash -c ws53 flash firmware.fwpkg
hisiflash -c hi3322 flash firmware.fwpkg  # 也接受别名 3322
hisiflash -c bs21e flash firmware.fwpkg
```

未指定 `--chip` 时，CLI 先尝试从固件路径中的 profile 名称推断；推断失败时，交互终端会提示选择，非交互模式则报错。`bs25` 虽可被识别，但当前会明确报告 TypeSix 后端未实现。

### 只烧录指定分区

```bash
hisiflash flash -p /dev/ttyUSB0 --filter "app,nv" firmware.fwpkg
```

### 查看固件信息

```bash
hisiflash info firmware.fwpkg
```

### 写入裸机二进制

```bash
hisiflash write -p /dev/ttyUSB0 \
    --loaderboot loaderboot.bin \
    --bin app.bin:0x00800000 \
    --bin nv.bin:0x003F0000
```

### 擦除全部 Flash

```bash
hisiflash erase -p /dev/ttyUSB0 --all
```

### 读取 WS63 Flash 区间

```bash
hisiflash -c ws63 read firmware.fwpkg \
    --address 0x00800000 \
    --size 0x10000 \
    --output app-backup.bin

# app-only FWPKG 需要额外提供 LoaderBoot
hisiflash -c ws63 read app-only.fwpkg \
    --loaderboot loaderboot.bin \
    --address 0x00800000 --size 65536 --output app-backup.bin
```

`read` 当前只对 `ws63` profile 开放。`--size` 必须大于 0，地址区间不能溢出 32 位地址空间。`--loaderboot` 仅用于不含 LoaderBoot 的 app-only FWPKG；包内已有 LoaderBoot 时再传该参数会直接报错。数据先写入输出目录中的临时文件，成功并 `sync_all` 后再次检查取消，再使用 no-clobber 方式发布；`persist_noclobber` 成功是输出提交点。提交点前失败或取消不会发布结果，提交点后只会留下完整文件，已有目标始终不会被覆盖。读取成功后默认不复位，可显式传入 `--reset`。

### 烧录控制与安全选项

`flash`、`write` 和 `write-program` 共享以下选项：

| 选项 | 默认值 | 说明 |
|---|---:|---|
| `--erase-mode <normal\|all\|none\|maintenance>` | `normal` | `normal` 按分区擦除；`all` 首次全片擦除后不再逐分区擦除；`none` 不擦除；`maintenance` 对 NV 使用维护标志 |
| `--packet-size <1024\|2048\|4096\|8192>` | `1024` | 非 LoaderBoot 分区的 YMODEM 发送包大小；LoaderBoot 和接收方向仍使用 1 KiB 数据包 |
| `--burn-interval <1..30>` | `10` ms | Boot ROM 握手/控制间隔 |
| `--before-reset` | profile 默认 | 强制使用 profile 的 AT 复位；profile 未配置安全命令时失败 |
| `--no-before-reset` | profile 默认 | 禁用握手前 AT 复位 |
| `--no-reset` | 关闭 | 烧录/写入成功后不发送 SEBOOT reset |
| `--allow-irreversible` | 关闭 | 允许 FWPKG 中不可逆的 OTP/eFuse 分区写入 |

默认情况下，若所选 profile 配置了 AT 复位命令，连接阶段会自动尝试；`--before-reset` / `--no-before-reset` 分别对应强制和禁用策略。OTP/eFuse 分区若未传 `--allow-irreversible`，会在任何分区传输或擦写前拒绝执行。

### 串口监控（monitor）

```bash
# 默认监控（默认 115200，默认 clean-output）
hisiflash monitor -p /dev/ttyUSB0

# 开启时间戳
hisiflash monitor -p /dev/ttyUSB0 --timestamp

# 原样输出（不过滤控制字符）
hisiflash monitor -p /dev/ttyUSB0 --raw
```

快捷键：
- `Ctrl+C`：退出 monitor
- `Ctrl+R`：触发 DTR/RTS 复位并自动检查是否有新串口输出
- `Ctrl+T`：切换时间戳显示

输出流约定：
- TTY 模式：串口数据与状态提示都输出到 `stderr`，优先保证交互对齐
- 非 TTY 模式：串口数据输出到 `stdout`，状态/提示输出到 `stderr`

## 命令行参数

```
hisiflash [OPTIONS] <COMMAND>

Commands:
  flash          烧录 FWPKG 固件包
  write          写入裸机二进制文件
  write-program  写入单个程序二进制
  erase          擦除 Flash
  read           读取 WS63 的有界 Flash 区间
  info           显示固件信息
  list-ports     列出可用串口
  monitor        串口监控
  completions    生成 Shell 补全脚本
  help           显示帮助信息

Options:
  -p, --port <PORT>      串口设备 [env: HISIFLASH_PORT]
  -b, --baud <BAUD>      波特率；未指定时使用 profile 推荐值 [env: HISIFLASH_BAUD]
  -c, --chip <CHIP>      具体芯片 profile [env: HISIFLASH_CHIP]
      --lang <LANG>      语言/地区 (如 en, zh-CN) [env: HISIFLASH_LANG]
  -v, --verbose...       详细输出级别 (-v, -vv, -vvv)
  -q, --quiet            静默模式
      --non-interactive  非交互模式 [env: HISIFLASH_NON_INTERACTIVE]
      --confirm-port     强制确认端口选择
      --list-all-ports   列出所有端口（包括未知类型）
  -h, --help             显示帮助
  -V, --version          显示版本
```

## 环境变量

| 变量 | 说明 | 默认值 |
|------|------|--------|
| `HISIFLASH_PORT` | 默认串口 | - |
| `HISIFLASH_BAUD` | 覆盖 profile 推荐波特率 | profile 决定（WS 系通常 921600，BS 系通常 460800） |
| `HISIFLASH_CHIP` | 具体芯片 profile | 从固件名推断或交互选择 |
| `HISIFLASH_LANG` | 语言/地区 (如 en, zh-CN) | 自动检测 |
| `HISIFLASH_NON_INTERACTIVE` | 非交互模式 | false |
| `RUST_LOG` | 日志级别 | warn（`-v` 时为 info） |

## 可靠性与重试机制

hisiflash 内置多层重试机制，确保烧录过程的可靠性：

| 操作 | 重试次数 | 说明 |
|------|---------|------|
| profile AT 自动复位 | 握手期间周期重试 | 使用 profile 配置的命令与波特率；可用 `--before-reset` / `--no-before-reset` 控制 |
| 打开串口 | 3 次 | 串口被占用或设备未就绪时自动重试 |
| 连接握手 | 7 次 | 设备未响应时多次尝试握手 |
| 下载传输 | 3 次 | 数据传输失败时自动重试 |
| YMODEM 块 | 10 次 | 单个数据块传输失败时重试 |

这些参数参考了 esptool 和 espflash 的最佳实践，在大多数情况下无需手动配置。

连接器通过同一串口发送 profile 对应的 AT reset，不等待 `OK`，随后立即进入
SEBOOT 握手；尚未连接时会周期重试。不同 profile 的命令和 AT 波特率并不相同，
且部分 profile 没有安全的 AT 命令；此时 `Auto` 退回手动复位，显式
`--before-reset` 则会失败。握手控制间隔由 `--burn-interval` 设置，范围 1–30 ms，
默认 10 ms。应答按完整 SEBOOT 帧和 CRC 校验；这些行为已有主机侧协议测试，
但尚不构成各型号的硬件在环验证。

## 中断语义（Ctrl-C）

hisiflash 在 CLI 和库层都实现了中断传播，`Ctrl-C` 会尽快结束当前流程，而不是等待整轮重试完成：

- 握手阶段：连接重试与等待延时可被立即中断
- SEBOOT 阶段：等待 Magic 的循环可被立即中断
- YMODEM 阶段：等待 `C`、分块发送、EOT/finish 都可被立即中断
- 下载重试：若失败原因为 `Interrupted`，不会继续 `Retrying...`，直接退出

这保证了交互场景下的可控性，也避免脚本环境中出现“中断后仍继续写入”的风险。

## 国际化 (i18n)

hisiflash 支持多语言界面：

- **自动检测**：默认自动检测系统语言
- **手动设置**：使用 `--lang` 参数或 `HISIFLASH_LANG` 环境变量

**支持的语言**：

| 语言 | 代码 |
|------|------|
| English | `en` |
| 简体中文 | `zh-CN` |

**使用示例**：

```bash
# 使用英文界面
hisiflash --lang en list-ports

# 使用中文界面
hisiflash --lang zh-CN list-ports

# 通过环境变量设置
export HISIFLASH_LANG=zh-CN
hisiflash list-ports
```

## 配置文件

hisiflash 支持 TOML 格式的配置文件：

**本地配置** (当前目录): `hisiflash.toml` 或 `hisiflash_ports.toml`

**全局配置**: `~/.config/hisiflash/config.toml`

```toml
[port.connection]
serial = "/dev/ttyUSB0"
baud = 921600

[flash]
late_baud = false

# 自定义 USB 设备用于自动检测
[[port.usb_device]]
vid = 0x1A86
pid = 0x7523
```

## Shell 补全

详见 [安装 Shell 补全](#安装-shell-补全可选) 章节。

生成补全脚本的基本命令：

```bash
# 查看支持的 shell
hisiflash completions --help

# 生成指定 shell 的补全脚本
hisiflash completions <bash|zsh|fish|powershell|elvish>

# PowerShell
hisiflash completions powershell > _hisiflash.ps1
```

## 作为库使用

添加依赖到 `Cargo.toml`:

```toml
[dependencies]
hisiflash = "0.1"
```

示例代码:

```rust
use hisiflash::{ChipFamily, Fwpkg};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    // 解析固件包
    let fwpkg = Fwpkg::from_file("firmware.fwpkg")?;
    
    // 创建烧录器并连接
    let chip = ChipFamily::Ws63;
    let mut flasher = chip.create_flasher("/dev/ttyUSB0", 921600, false, 0)?;
    flasher.connect()?;
    
    // 烧录固件
    flasher.flash_fwpkg(&fwpkg, None, &mut |name, current, total| {
        println!("Flashing {}: {}/{}", name, current, total);
    })?;
    
    // 复位设备
    flasher.reset()?;
    
    Ok(())
}
```

## 项目结构

```
hisiflash/
├── Cargo.toml              # Workspace 配置
├── README.md               # 本文件
├── docs/                   # 文档
│   ├── REQUIREMENTS.md     # 需求文档
│   ├── ARCHITECTURE.md     # 架构设计
│   ├── COMPARISON.md       # 功能对比分析
│   ├── testing/            # 测试与发布验证
│   │   ├── MANUAL_CHECKLIST.md
│   │   ├── AUTOMATED_TESTS.md
│   │   └── RELEASE_VALIDATION.md
│   └── protocols/          # 协议文档
│       └── PROTOCOL.md     # SEBOOT 协议规范
├── hisiflash/              # 核心库
│   ├── Cargo.toml
│   └── src/
│       ├── lib.rs
│       ├── error.rs        # 错误类型
│       ├── device/         # 设备发现与分类
│       │   └── mod.rs      # 端点发现 + USB VID/PID 分类
│       ├── port/           # Port 抽象 (跨平台)
│       │   ├── mod.rs
│       │   ├── native.rs
│       │   └── wasm.rs
│       ├── protocol/       # 协议实现
│       │   ├── mod.rs
│       │   ├── seboot.rs   # SEBOOT 协议
│       │   ├── crc.rs      # CRC16-XMODEM
│       │   └── ymodem.rs   # YMODEM 可配置发送 + 流式 1K 接收
│       ├── image/          # 固件格式
│       │   ├── mod.rs
│       │   └── fwpkg.rs    # FWPKG 解析
│       └── target/         # 芯片支持
│           ├── mod.rs
│           ├── chip.rs     # Flasher trait
│           ├── profile.rs  # 具体型号能力、可用性和验证级别
│           ├── options.rs  # 擦除/分包/控制间隔/reset/安全选项
│           └── ws63/
│               ├── mod.rs
│               ├── protocol.rs
│               ├── image_plan.rs # FWPKG 分区到命令的安全规划
│               └── flasher.rs
└── hisiflash-cli/          # CLI 工具
    ├── Cargo.toml
    ├── locales/            # 国际化翻译
    │   ├── en.yml
    │   └── zh-CN.yml
    └── src/
        ├── main.rs
        ├── config.rs       # 配置文件支持
        ├── serial.rs       # 交互式串口选择
        └── commands/
            ├── flash.rs
            ├── read.rs     # WS63 有界读取与 no-clobber 完整文件输出
            └── monitor.rs
```

## 开发

### 构建

```bash
cargo build
```

### 测试

```bash
cargo test
```

### 格式化

```bash
cargo fmt
```

### Lint

```bash
cargo clippy
```

## 测试与验证文档

- 手工联测操作手册：`docs/testing/MANUAL_RUNBOOK.md`
- 手动测试清单：`docs/testing/MANUAL_CHECKLIST.md`
- 自动化测试说明：`docs/testing/AUTOMATED_TESTS.md`
- 发布前验证清单：`docs/testing/RELEASE_VALIDATION.md`

## 协议参考

本项目参考了以下开源项目的协议实现：

- [ws63flash](https://github.com/example/ws63flash) - WS63 协议逆向工程
- [espflash](https://github.com/esp-rs/espflash) - Rust 架构参考
- [esptool](https://github.com/espressif/esptool) - 功能参考

## 许可证

本项目采用双许可证：

- MIT License
- Apache License 2.0

详见 [LICENSE-MIT](LICENSE-MIT) 和 [LICENSE-APACHE](LICENSE-APACHE)。

## 致谢

感谢所有参考项目的贡献者们！

## 贡献

欢迎提交 Issue 和 Pull Request！
