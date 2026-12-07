# hisiflash-cli

`hisiflash-cli` 是 `hisiflash` 项目的命令行应用 crate，二进制名为 `hisiflash`，面向 HiSilicon 芯片固件烧录与调试流程。

> ✅ CLI 行为已做固化：命令结构、参数语义、交互流程、输出约定与退出码按兼容性策略维护。

## 定位

- 为终端用户提供开箱即用的烧录/擦除/信息查询/监控命令
- 在 `hisiflash` 库能力上封装交互式体验、配置文件与多语言输出
- 兼容自动化场景（非交互、环境变量、JSON 输出）

## 主要命令

- `flash`：烧录 FWPKG 固件包
- `write`：写入多个裸机二进制片段
- `write-program`：写入单个程序二进制
- `erase`：擦除 Flash
- `read`：通过 LoaderBoot 读取 WS63 的有界 Flash 区间
- `info`：显示固件包信息
- `list-ports`：列出串口
- `monitor`：串口监控
- `completions`：生成 shell 补全

## 安装

### 从 crates.io 安装

```bash
cargo install hisiflash-cli
```

### 从源码安装

在仓库根目录执行：

```bash
cargo install --path hisiflash-cli
```

### 使用 cargo-binstall（预编译包）

```bash
cargo binstall hisiflash-cli
```

## 快速开始

```bash
# 查看帮助
hisiflash --help

# 列出串口
hisiflash list-ports

# 自动检测串口并烧录
hisiflash flash firmware.fwpkg

# 指定串口烧录
hisiflash flash -p /dev/ttyUSB0 firmware.fwpkg

# 擦除全部（危险操作）
hisiflash erase -p /dev/ttyUSB0 --all

# 读取 WS63 Flash；目标文件必须不存在
hisiflash -c ws63 read firmware.fwpkg \
  --address 0x00800000 --size 0x10000 --output backup.bin

# 串口监控
hisiflash monitor -p /dev/ttyUSB0
```

## Profile 与可用性

- `ws63`：串口 SEBOOT 和 readback 可用，验证级别为 `ProtocolTested`。
- `ws53`、HI/NB/SW profile（包括 `hi3322`，兼容别名 `3322`），以及除 `bs25` 外的已登记 BS profile：复用 WS63 SEBOOT 串口后端，但当前验证级别仅为 `Configured`，readback 未开放。
- `bs25`：名称可被 CLI 识别，但 TypeSix 后端尚未实现，会在串口选择/打开前失败。
- USB DFU：所有 profile 当前均不可用。工具能识别 USB 转串口 VID/PID，不代表具备 USB DFU 传输后端。

`ProtocolTested` 表示主机侧自动化协议测试通过，**不是硬件在环（HIL）验证**；`Configured` 也不表示型号已经过实机烧录验证。

## 烧录控制

`flash`、`write`、`write-program` 提供：

- `--erase-mode normal|all|none|maintenance`：四种擦除策略，默认 `normal`。
- `--packet-size 1024|2048|4096|8192`：非 LoaderBoot 分区的发送包大小，默认 1024。
- `--burn-interval 1..30`：Boot ROM 握手/控制间隔（毫秒），默认 10。
- `--before-reset` / `--no-before-reset`：强制或禁用 profile 的握手前 AT reset；不指定时使用 `Auto`。
- `--no-reset`：禁止烧录/写入成功后的 SEBOOT reset。
- `--allow-irreversible`：允许 FWPKG 中 OTP/eFuse 分区的不可逆写入；默认拒绝。

`erase` 和 `read` 同样接受握手前 reset 与 `--burn-interval` 控制。两者成功后默认不复位，需要时传 `--reset`。

## Readback 输出保证

`read` 仅对 `ws63` profile 开放，要求一个 FWPKG 作为 LoaderBoot/上下文；app-only FWPKG 必须再传 `--loaderboot <path>`。若 FWPKG 已包含 LoaderBoot，再传外部 `--loaderboot` 会 fail-closed 报错，不会静默覆盖包内 LoaderBoot。`--size` 必须非零，且 `address + size - 1` 不得溢出 `u32`。

输出先写入目标目录内的临时文件，成功后刷新、同步并再次检查取消，然后使用 no-clobber 持久化。`persist_noclobber` 成功是输出提交点：提交点前失败或取消不会发布结果，提交点后只可能保留完整文件；已有目标不会被覆盖。读取方向固定使用 YMODEM-1K，`--packet-size` 不适用于 `read`。

## 配置与环境变量

支持本地与全局 TOML 配置：

- 本地：`hisiflash.toml` / `hisiflash_ports.toml`
- 全局：`~/.config/hisiflash/config.toml`

常用环境变量：

- `HISIFLASH_PORT`
- `HISIFLASH_BAUD`
- `HISIFLASH_CHIP`
- `HISIFLASH_LANG`
- `HISIFLASH_NON_INTERACTIVE`
- `RUST_LOG`

## 交互与自动化

- 交互式串口选择（多设备场景）
- `--non-interactive`：CI/CD 友好，禁用交互
- `--quiet` / `-v -vv -vvv`：控制输出粒度
- 部分命令支持 `--json` 结构化输出（如 `info`、`list-ports`）

## 开发与验证

在仓库根目录执行：

```bash
cargo run --bin hisiflash -- --help
cargo test -p hisiflash-cli
cargo clippy -p hisiflash-cli --all-targets -- -D warnings
```

更多信息请参考：

- 根 `README.md`
- `hisiflash-cli/src/main.rs`
- `docs/testing/AUTOMATED_TESTS.md`
- `docs/testing/CLI_COMPATIBILITY_MATRIX.md`
