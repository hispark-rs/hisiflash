# HiSilicon SEBOOT Protocol Specification

本文档描述 hisiflash 当前实现的 WS63 风格 SEBOOT 串口协议。其他 profile 可能复用该后端，但 profile 登记不等于对应芯片已经过硬件验证；BS25 需要不同的 TypeSix 后端，当前不可用。

## 1. 概述

SEBOOT (Secure Boot) 是海思芯片使用的引导加载程序协议，支持：
- 通过 UART 下载固件
- eFuse/OTP 编程
- Flash 存储管理
- 设备配置

协议基于简单的帧格式，使用 CRC16 校验。

> 验证边界：本文列出的帧构造、解析和状态机已有主机侧协议向量/自动化测试；当前仓库不据此声明任何具体芯片已完成硬件在环（HIL）验证。命令类型出现在协议枚举中，也不代表 CLI 已提供对应操作或传输后端。

## 2. 帧格式

所有 SEBOOT 命令使用以下帧结构：

```
┌──────────┬──────────┬──────┬───────┬─────────────────┬──────────┐
│  MAGIC   │  LENGTH  │ TYPE │ ~TYPE │      DATA       │   CRC    │
│ (4 bytes)│ (2 bytes)│ (1B) │ (1B)  │   (variable)    │ (2 bytes)│
└──────────┴──────────┴──────┴───────┴─────────────────┴──────────┘
```

### 2.1 字段说明

| 字段 | 大小 | 描述 |
|------|------|------|
| Magic | 4 字节 | 固定值 `0xDEADBEEF` (小端序: `EF BE AD DE`) |
| Length | 2 字节 | 整帧长度，包含所有字段 (小端序) |
| Type | 1 字节 | 命令类型码 |
| ~Type | 1 字节 | Type 的位取反，或高低 4 位交换 `(cmd << 4) \| (cmd >> 4)` |
| Data | 可变 | 命令特定数据 |
| CRC16 | 2 字节 | 前面所有字节的 CRC16-XMODEM (小端序) |

### 2.2 CRC16-XMODEM 计算

```rust
fn crc16_xmodem(data: &[u8]) -> u16 {
    let mut crc: u16 = 0x0000;
    for byte in data {
        crc ^= (*byte as u16) << 8;
        for _ in 0..8 {
            if crc & 0x8000 != 0 {
                crc = (crc << 1) ^ 0x1021;
            } else {
                crc <<= 1;
            }
        }
    }
    crc
}
```

- 多项式: `0x1021`
- 初始值: `0x0000`
- 无最终异或
- 输入/输出不反转

## 3. 命令类型

| 代码 | 名称 | 描述 |
|------|------|------|
| `0xF0` | Handshake | 建立连接，协商波特率 |
| `0xE1` | ACK | 设备响应帧 |
| `0xD2` | DownloadFlashImage | 下载固件到 Flash |
| `0xC3` | DownloadOtpEfuse | 写入 OTP/eFuse 数据 |
| `0xB4` | UploadData | 从设备读取数据 |
| `0xA5` | ReadOtpEfuse | 读取 OTP/eFuse 数据 |
| `0x96` | FlashLock | 锁定 Flash 区域 |
| `0x87` | Reset | 复位设备 |
| `0x78` | DownloadFactoryBin | 下载工厂校准数据 |
| `0x69` | DownloadVersion | 下载版本信息 |
| `0x5A` | SetBaudRate | 更改 UART 波特率 |
| `0x4B` | DownloadNv | 下载 NV (非易失性) 数据 |
| `0x1E` | SwitchDfu | 切换到 DFU 模式 |

## 4. 命令详情

### 4.1 握手命令 (0xF0)

建立连接并协商通信参数。

**帧结构 (18 字节):**
```
+--------+--------+------+-------+----------+----------+----------+----------+--------+
| Magic  | Length | Type | ~Type | BaudRate | DataBits | StopBits | Parity   | CRC16  |
+--------+--------+------+-------+----------+----------+----------+----------+--------+
| 4 B    | 2 B    | 0xF0 | 0x0F  | 4 B      | 1 B      | 1 B      | 1 B      | 2 B    |
+--------+--------+------+-------+----------+----------+----------+----------+--------+
```

**参数:**
- BaudRate: 目标波特率 (如 115200, 921600)
- DataBits: 通常为 8
- StopBits: 通常为 1
- Parity: 0 = 无, 1 = 奇校验, 2 = 偶校验

**示例 (115200 波特率):**
```
EF BE AD DE    // Magic
12 00          // Length = 18
F0 0F          // Type = Handshake
00 C2 01 00    // BaudRate = 115200
08             // DataBits = 8
01             // StopBits = 1
00             // Parity = None
00             // FlowCtrl = None
XX XX          // CRC16
```

### 4.2 ACK 响应 (0xE1)

设备对命令的响应。

**帧结构 (12 字节):**
```
+--------+--------+------+-------+--------+-----------+--------+
| Magic  | Length | Type | ~Type | Result | ErrorCode | CRC16  |
+--------+--------+------+-------+--------+-----------+--------+
| 4 B    | 2 B    | 0xE1 | 0x1E  | 1 B    | 1 B       | 2 B    |
+--------+--------+------+-------+--------+-----------+--------+
```

**结果码:**
- `0x5A` - 成功
- 其他任意值 - 失败（不能只把 `0x00` 当作失败）

最后一个状态/错误字节在成功响应中也可能非零（已知 ROM 响应可为 `0xA5`）；成功与否只由 result 字节是否为 `0x5A` 决定。实现仍会严格校验 12 字节长度、Magic、类型/反码与 CRC。

**成功 ACK 示例:**
```
EF BE AD DE 0C 00 E1 1E 5A 00 XX XX
```

### 4.3 下载 Flash 镜像 (0xD2)

下载二进制数据到 Flash 存储器。

**帧结构 (24 字节):**
```
+--------+--------+------+-------+----------+---------+-----------+--------+--------+--------+
| Magic  | Length | Type | ~Type | FileAddr | FileLen | EraseSize | Formal | ~Formal| CRC16  |
+--------+--------+------+-------+----------+---------+-----------+--------+--------+--------+
| 4 B    | 2 B    | 0xD2 | 0x2D  | 4 B      | 4 B     | 4 B       | 1 B    | 1 B    | 2 B    |
+--------+--------+------+-------+----------+---------+-----------+--------+--------+--------+
```

**参数:**
- FileAddr: 写入的 Flash 地址
- FileLen: 写入的数据大小
- EraseSize: 写入前擦除的大小；`0xFFFFFFFF` 表示全部擦除，`0` 表示不擦除。normal/maintenance 模式按 FWPKG `burn_size` 向上对齐到 4 KiB。
- Formal: `0`=普通 Flash，`2`=ROM，`3`=eMMC。

**擦除全部 Flash 时:**
```
ADDR = 0x00000000
LEN = 0x00000000  
ERASE = 0xFFFFFFFF
CONST = 0x00 0xFF
```

### 4.4 设置波特率 (0x5A)

更改 UART 通信速度。

**帧结构:**
```
+--------+--------+------+-------+----------+--------+--------+
| Magic  | Length | Type | ~Type | BaudRate | Magic2 | CRC16  |
+--------+--------+------+-------+----------+--------+--------+
| 4 B    | 2 B    | 0x5A | 0xA5  | 4 B      | 4 B    | 2 B    |
+--------+--------+------+-------+----------+--------+--------+
```

**常见波特率值 (小端序):**

| 波特率 | 值 |
|--------|-------------|
| 115200 | 00 C2 01 00 |
| 921600 | 00 10 0E 00 |

**参数:**
- BaudRate: 新波特率
- Magic2: 通常为 `0x0108`

### 4.5 下载 NV (0x4B)

下载非易失性配置数据。

**帧结构 (26 字节):**
```
+--------+--------+------+-------+------+------+-----------+------------+------+--------+
| Magic  | Length | Type | ~Type | Addr | Len  | EraseSize | EncItemCnt | Flag | CRC16  |
+--------+--------+------+-------+------+------+-----------+------------+------+--------+
| 4 B    | 2 B    | 0x4B | 0xB4  | 4 B  | 4 B  | 4 B       | 2 B        | 2 B  | 2 B    |
+--------+--------+------+-------+------+------+-----------+------------+------+--------+
```

### 4.6 复位 (0x87)

烧录后复位设备。

**帧结构 (12 字节):**
```
+--------+--------+------+-------+----------+--------+
| Magic  | Length | Type | ~Type | Reserved | CRC16  |
+--------+--------+------+-------+----------+--------+
| 4 B    | 2 B    | 0x87 | 0x78  | 2 B      | 2 B    |
+--------+--------+------+-------+----------+--------+
```

Reserved 数据: `00 00`

### 4.7 上传 Flash 数据 (0xB4)

WS63 readback 在 LoaderBoot 运行后发送 `UploadData`，随后以 YMODEM-1K 接收设备上传的数据。

**帧结构（18 字节）：**

```
+--------+--------+------+-------+----------+----------+--------+
| Magic  | Length | Type | ~Type | DataLen  | Address  | CRC16  |
+--------+--------+------+-------+----------+----------+--------+
| 4 B    | 2 B    | 0xB4 | 0x4B  | 4 B LE   | 4 B LE   | 2 B LE |
+--------+--------+------+-------+----------+----------+--------+
```

注意 payload 的字段顺序是 `DataLen` 后 `Address`。主机在发送命令并收到严格校验的成功 ACK 后，启动 YMODEM 接收状态机。CLI 只允许非零长度，并拒绝 `address + size - 1` 超出 32 位地址空间的请求。

## 5. 镜像类型

下载镜像时支持以下类型：

| 值 | 类型 | 描述 |
|----|------|------|
| 0 | Loader | 第一阶段引导加载程序 (LoaderBoot) |
| 1 | Normal | 普通固件分区 |
| 2 | KvNv | 键值 NV 存储 |
| 3 | Efuse | eFuse 数据 |
| 4 | Otp | OTP 数据 |
| 5 | FlashBoot | 第二阶段加载程序 |
| 6 | Factory | 工厂校准数据 |
| 7 | Version | 版本信息 |
| 8-10 | Security A/B/C | 安全分区 |
| 11 | ProtocolA | 协议分区 |
| 12 | AppsA | 应用分区 |
| 13 | RadioConfig | 射频配置 |

## 6. YMODEM 数据传输协议

发送下载命令并收到 ACK 后，使用 YMODEM 传输数据。hisiflash 默认发送标准 1 KiB 数据包；对非 LoaderBoot 下载可选择 vendor 扩展的 2/4/8 KiB 包。Block 0 和结束块始终是 128 字节 SOH 包，上传接收方向始终是标准 YMODEM-1K。

### 6.1 控制字符

| 字符 | 值 | 描述 |
|------|-----|------|
| SOH | 0x01 | 128 字节数据包头 |
| STX | 0x02 | 1024 字节数据包头 |
| DATA-2K | 0x0A | vendor 扩展 2048 字节数据包头（仅发送） |
| DATA-4K | 0x0B | vendor 扩展 4096 字节数据包头（仅发送） |
| DATA-8K | 0x0C | vendor 扩展 8192 字节数据包头（仅发送） |
| EOT | 0x04 | 传输结束 |
| ACK | 0x06 | 确认 |
| NAK | 0x15 | 否定确认 |
| C | 0x43 | 'C' 请求 CRC 模式 |

### 6.2 数据包格式

**128 字节包 (SOH):**
```
┌─────┬─────┬─────┬────────────┬──────────┐
│ SOH │ SEQ │ ~SEQ│   DATA     │  CRC16   │
│(1B) │(1B) │(1B) │  (128B)    │   (2B)   │
└─────┴─────┴─────┴────────────┴──────────┘
总长: 133 字节
```

**1024 字节包 (STX):**
```
┌─────┬─────┬─────┬────────────┬──────────┐
│ STX │ SEQ │ ~SEQ│   DATA     │  CRC16   │
│(1B) │(1B) │(1B) │  (1024B)   │   (2B)   │
└─────┴─────┴─────┴────────────┴──────────┘
总长: 1029 字节
```

**可配置发送数据包：**

| `--packet-size` | Header | 数据长度 | 帧总长 |
|---:|---:|---:|---:|
| 1024（默认） | `0x02` | 1024 | 1029 |
| 2048 | `0x0A` | 2048 | 2053 |
| 4096 | `0x0B` | 4096 | 4101 |
| 8192 | `0x0C` | 8192 | 8197 |

每种包都使用 `HEADER, SEQ, ~SEQ, DATA, CRC16` 结构，尾包用 `0x00` 补齐，CRC16 覆盖补齐后的完整数据区并按高字节在前发送。LoaderBoot 传输保持 1 KiB；接收器只接受 `0x02` 的 1 KiB 数据块，不接受扩展 header。

### 6.3 传输流程

```
发送方                          接收方
   │                              │
   │      等待 'C'                │
   │<─────────────────────────────│
   │                              │
   │    Block 0 (文件信息)        │
   │  SOH 00 FF [filename\0size]  │
   │─────────────────────────────>│
   │                              │
   │           ACK                │
   │<─────────────────────────────│
   │                              │
   │    Block 1-N (数据)          │
   │  HDR xx yy [configured data] │
   │─────────────────────────────>│
   │                              │
   │           ACK                │
   │<─────────────────────────────│
   │                              │
   │           EOT                │
   │─────────────────────────────>│
   │                              │
   │           ACK                │
   │<─────────────────────────────│
   │                              │
   │    Block 0 (结束标记)        │
   │  SOH 00 FF [空数据]          │
   │─────────────────────────────>│
   │                              │
   │           ACK                │
   │<─────────────────────────────│
```

### 6.4 Block 0 (文件信息包)

```
┌────────────────────────┬───────────────────────┬─────────┐
│      FILENAME          │       FILESIZE        │ PADDING │
│   (NUL terminated)     │ (decimal ASCII, NUL)  │  (0x00) │
└────────────────────────┴───────────────────────┴─────────┘
```

示例: 文件名 "app.bin", 大小 4660 字节
```
61 70 70 2E 62 69 6E 00 34 36 36 30 00 00 00 ...
a  p  p  .  b  i  n  \0 4  6  6  0  \0 padding
```

### 6.5 上传接收状态机

WS63 `UploadData` 使用流式 YMODEM-1K 接收器：

1. 主机发送 `C` 请求 CRC 模式，并接收/校验 SOH Block 0。
2. 主机回复 `ACK, C`，随后只接收 1024 字节 STX 数据块。
3. 序号、反码和 CRC16 均校验通过后才写入输出；重复的上一块只再次 ACK，不重复写入。
4. CRC、协议或超时错误会请求重传；达到重试上限、输出写入失败或取消时，尽力发送两个 `CAN`。
5. 只写入调用方要求的精确字节数，丢弃最后一块的 padding；提前 EOT 会失败。
6. 数据完成后要求 `EOT`，回复 `ACK, C`，再要求一个空 SOH Block 0 才结束会话。

## 7. FWPKG 固件包格式

### 7.1 文件结构

```
┌───────────────────────────────┐
│     FWPKG Header (12 bytes)   │
├───────────────────────────────┤
│    BIN Info #0 (56 bytes)     │
├───────────────────────────────┤
│    BIN Info #1 (56 bytes)     │
├───────────────────────────────┤
│           ...                 │
├───────────────────────────────┤
│    BIN Info #N (56 bytes)     │
├───────────────────────────────┤
│                               │
│       Binary Data             │
│                               │
└───────────────────────────────┘
```

### 7.2 FWPKG Header

```rust
#[repr(C, packed)]
pub struct FwpkgHeader {
    /// 魔数: 0xDFADBEEF (小端存储)
    pub magic: u32,
    /// CRC16-XMODEM (从 cnt 字段到所有 bin_info 结束)
    pub crc: u16,
    /// BIN 文件数量 (最大 16)
    pub cnt: u16,
    /// 固件总大小
    pub len: u32,
}
```

| 字段 | 偏移 | 大小 | 描述 |
|------|------|------|------|
| magic | 0 | 4 | `0xDFADBEEF` (小端存储) |
| crc | 4 | 2 | CRC16 校验 |
| cnt | 6 | 2 | 分区数量 (最大 16) |
| len | 8 | 4 | 固件总大小 |

### 7.3 BIN Info 结构

```rust
#[repr(C, packed)]
pub struct FwpkgBinInfo {
    /// 文件名 (最大 31 字符 + NUL)
    pub name: [u8; 32],
    /// 在 fwpkg 中的偏移
    pub offset: u32,
    /// 文件长度
    pub length: u32,
    /// 烧写地址
    pub burn_addr: u32,
    /// 烧写大小
    pub burn_size: u32,
    /// 类型: 0=loaderboot, 1=普通固件
    pub type_2: u32,
}
```

| 字段 | 偏移 | 大小 | 描述 |
|------|------|------|------|
| name | 0 | 32 | 文件名 |
| offset | 32 | 4 | 在包中的偏移 |
| length | 36 | 4 | 文件长度 |
| burn_addr | 40 | 4 | 烧写目标地址 |
| burn_size | 44 | 4 | 烧写大小 |
| type_2 | 48 | 4 | 分区类型 |

**type_2 类型定义:**
- `0` = LoaderBoot (必须首先烧写)
- `1` = 普通固件分区

## 8. 烧写流程

### 8.1 完整烧写流程

```
┌─────────────────────────────────────────────────────────────┐
│                    1. 解析 FWPKG                            │
│  - 读取 header, 验证 magic 和 CRC                           │
│  - 解析所有 bin_info                                        │
│  - 找到 loaderboot (type_2 == 0)                           │
└─────────────────────────────────────────────────────────────┘
                              │
                              ▼
┌─────────────────────────────────────────────────────────────┐
│                 2. 握手建立连接                              │
│  - 发送 CMD_HANDSHAKE (带波特率)                            │
│  - 等待 ACK 序列: EF BE AD DE 0C 00 E1 1E 5A 00            │
│  - 如果非115200, 切换本地波特率                             │
└─────────────────────────────────────────────────────────────┘
                              │
                              ▼
┌─────────────────────────────────────────────────────────────┐
│              3. YMODEM 传输 LoaderBoot                      │
│  - 等待 'C'                                                 │
│  - 发送 Block 0 (文件信息)                                  │
│  - 发送数据块 (1024B/块)                                    │
│  - 发送 EOT                                                 │
│  - 发送空 Block 0 结束                                      │
└─────────────────────────────────────────────────────────────┘
                              │
                              ▼
┌─────────────────────────────────────────────────────────────┐
│           4. (可选) 切换高波特率                             │
│  - 发送 CMD_SETBAUDR                                        │
│  - 等待 ACK                                                 │
│  - 切换本地波特率                                           │
└─────────────────────────────────────────────────────────────┘
                              │
                              ▼
┌─────────────────────────────────────────────────────────────┐
│            5. 循环烧写其他分区                               │
│  FOR each bin where type_2 == 1:                           │
│    - 发送 CMD_DOWNLOADI (地址, 长度, 擦除大小)              │
│    - 等待 ACK                                               │
│    - YMODEM 传输 bin 数据                                   │
│    - 延时 100ms (防止 MCU 不响应)                           │
└─────────────────────────────────────────────────────────────┘
                              │
                              ▼
┌─────────────────────────────────────────────────────────────┐
│                    6. 复位设备                               │
│  - 发送 CMD_RST                                             │
│  - 等待 "Reset" 或 "reset" 字符串                          │
└─────────────────────────────────────────────────────────────┘
```

### 8.2 时序图

```
Host                              Device
  |                                  |
  |--- Handshake (0xF0) ------------>|
  |<-- ACK (0xE1, 0x5A) -------------|
  |                                  |
  |--- SetBaudRate (0x5A) ---------->|  (可选)
  |<-- ACK (0xE1, 0x5A) -------------|
  |    [切换波特率]                  |
  |                                  |
  |--- DownloadFlashImage (0xD2) --->|
  |<-- ACK (0xE1, 0x5A) -------------|
  |                                  |
  |<-- 'C' (YMODEM ready) -----------|
  |--- YMODEM Data Blocks ---------->|
  |<-- ACK per block ----------------|
  |--- EOT ------------------------->|
  |<-- ACK (Transfer complete) ------|
  |                                  |
  |--- Reset (0x87) ---------------->|
  |<-- ACK (0xE1, 0x5A) -------------|
  |    [设备复位]                    |
```

### 8.3 擦除流程

FWPKG 规划器支持四种模式；CLI 参数为 `--erase-mode`，同时接受名称或数字 `0/1/2/3`：

| 名称 | 数字 | `EraseSize` / NV 行为 |
|---|---:|---|
| `normal` | 0 | 每个可写分区按 FWPKG `burn_size` 向上对齐到 4 KiB；KV/NV 使用 `0x4B` normal 标志 |
| `all` | 1 | 第一个需要擦除的命令携带 `0xFFFF_FFFF`，之后为 0；KV/NV 按普通 flash 命令规划 |
| `none` | 2 | 所有分区 `EraseSize=0`；KV/NV 按普通 flash 命令规划，调用方负责确保目标区域可直接写入 |
| `maintenance` | 3 | 与 normal 相同的逐分区擦除；KV/NV 使用 `0x4B` maintenance 标志 |

擦除计划在传输前一次性生成；命令重试复用同一不可变计划，不会把 `all` 模式的全片擦除状态重复推进。

独立的 `erase --all` 流程为：

```
1. 握手建立连接
2. YMODEM 传输内置 LoaderBoot
3. 发送 CMD_DOWNLOADI (ADDR=0, LEN=0, ERASE=0xFFFFFFFF)
4. （可选，`--reset`）复位设备；默认不复位
```

### 8.4 裸机二进制烧写

```
1. 解析命令行参数: loaderboot.bin bin1@addr1 bin2@addr2 ...
2. 握手建立连接
3. YMODEM 传输用户提供的 loaderboot
4. (可选) 切换波特率
5. 循环:
   - 发送 CMD_DOWNLOADI
   - YMODEM 传输 bin 文件
6. 复位设备
```

### 8.5 WS63 有界读取

```
1. 校验 size > 0 且 address + size - 1 不溢出 u32
2. 从 FWPKG 提取 LoaderBoot；app-only FWPKG 需外部 `--loaderboot`；包内已有 LoaderBoot 时拒绝外部覆盖
3. 握手并传输 LoaderBoot
4. 发送 UploadData(0xB4)：payload = size LE + address LE
5. 严格校验成功 ACK
6. 使用固定 1 KiB 的 YMODEM 接收状态机流式写入临时文件
7. 完整成功后 flush + sync_all，再检查一次取消
8. 以 `persist_noclobber` 发布到目标路径；成功调用是输出提交点
```

读取只对 `ws63` profile 开放，成功后默认不发送 reset；CLI `--reset` 可显式开启。目标路径若已存在会在连接前拒绝。提交点前失败或取消会删除临时文件；提交点后只会留下完整输出，不会覆盖并发创建的目标。

### 8.6 会话控制与不可逆操作

- `--burn-interval` 控制 Boot ROM 握手/控制间隔，只接受 1–30 ms，默认 10 ms。
- 握手前 reset 策略为 `Auto` / `Always` / `Never`：CLI 分别对应不传参数、`--before-reset`、`--no-before-reset`。`Always` 在 profile 没有安全 AT 命令时失败。
- 烧录/写入完成后默认发送 SEBOOT reset，可用 `--no-reset` 禁用；`erase` 和 `read` 默认不在完成后 reset，可用 `--reset` 启用。
- FWPKG 中的 OTP/eFuse 分区默认拒绝执行。只有显式传入 `--allow-irreversible` 才会生成并执行 `0xC3` 写入；该检查发生在任何分区传输或擦写之前。

## 9. 签名格式 (ws63sign)

对于裸机程序，需要添加签名头才能运行。

### 9.1 签名头结构 (0x300 字节)

```
┌─────────────────────────────────────┐  0x000
│   Root Public Key Header (0x100)   │
├─────────────────────────────────────┤  0x100
│     Code Info Header (0x200)       │
└─────────────────────────────────────┘  0x300
```

### 9.2 Root Public Key Header

```rust
#[repr(C, packed)]
pub struct RootPubkHeader {
    pub image_id: u32,       // 0x4B0F2D1E
    pub struct_ver: u32,     // 0x00010000
    pub struct_len: u32,     // 0x100
    pub key_owner_id: u32,   // 0x40
    pub _unknown: u32,       // 0x1
    pub key_id: u32,         // 0x1
    pub key_alg: u32,        // 0x2A13C812 (Brainpool256)
    pub ecc_curve_type: u32, // 0x2A13C812
    pub key_len: u32,        // 0x40
    // ... padding to 0x100
}
```

### 9.3 Code Info Header

```rust
#[repr(C, packed)]
pub struct CodeInfoHeader {
    pub image_id: u32,       // 0x4B0F2D2D
    pub struct_ver: u32,     // 0x00010000
    pub struct_len: u32,     // 0x200
    pub signature_len: u32,
    pub version_ext: u32,
    pub mask_ver_ext: u32,
    pub msid_ext: u32,
    pub mask_msid_ext: u32,
    pub code_addr: u32,      // 代码地址
    pub code_len: u32,       // 代码长度 (16字节对齐)
    pub code_hash: [u8; 32], // SHA256 哈希
    pub code_enc_flag: u32,  // 0x3C7896E1 (无加密)
    // ... padding to 0x200
}
```

## 10. 重要常量

### 10.1 超时时间

| 操作 | 超时 |
|------|------|
| 单次连接握手窗口 | 30 秒（最多 7 次连接尝试） |
| 握手/控制间隔 | 1–30 ms 可配，默认 10 ms |
| 下载 YMODEM 等待 `C` | 30 秒 |
| 下载 YMODEM 单次 ACK | 1 秒，单块最多 10 次尝试 |
| 分区传输后的 SEBOOT ACK | 15 秒 |
| readback YMODEM 单次等待 | 约 1 秒，每阶段总预算约 10 秒 |
| readback 临时串口读取 | 100 ms，结束后恢复原超时 |

### 10.2 支持的波特率

Boot ROM 初始握手使用 115200。未显式传入 `--baud` 时，由 profile 选择推荐传输速率：WS63 风格 profile 通常为 921600，BS profile 为 460800。部分 BS profile 的元数据记录最高 2000000，但这不是 HIL 验证或稳定吞吐承诺。

### 10.3 地址映射 (WS63)

| 分区 | 典型地址 |
|------|----------|
| LoaderBoot | 烧写时自动处理 |
| FlashBoot | 0x220000 |
| App | 0x230000 |

## 11. 芯片特定说明

### 11.1 WS63
- 推荐传输波特率：921600；AT reset 为 `at+rst` @ 115200。
- 串口 SEBOOT 与有界 readback 标记为可用。
- 启用 YMODEM finish-without-C 兼容路径。
- `serial_validation=ProtocolTested`：主机侧协议测试通过，未声明 HIL 通过。

### 11.2 共享 WS63 SEBOOT 的已配置 profile

| Profile | 握手前 AT reset | AT 波特率 | 推荐传输波特率 | YMODEM finish-without-C |
|---|---|---:|---:|---|
| `ws53` | `at+rst` | 115200 | 921600 | 是 |
| `hi2113` | 无 | — | 921600 | 是 |
| `hi2131`, `hi2131c` | `at+reset` | 9600 | 921600 | 是 |
| `hi3322`（别名 `3322`） | `AT^RST` | 750000 | 921600 | 是 |
| `hi3372` | `at+reset` | 9600 | 921600 | 是 |
| `nb17`, `nb17e`, `nb18` | `AT+NRB` | 115200 | 921600 | 是 |
| `socmn2`, `sw21` | 无 | — | 921600 | 是 |
| `bs20`, `bs20c`, `bs20h`, `bs21`, `bs21a`, `bs21e`, `bs22`, `bs26`, `bs27a` | `AT+REBOOT` | 115200 | 460800 | 否 |
| `bs2x`（兼容宽泛 profile） | 无 | — | 460800 | 否 |

- 这些 profile 的串口后端可被选择，但 `serial_validation=Configured`，表示只完成参数登记；readback 未开放，且仍需逐型号硬件验证。
- BS profile 推荐传输波特率为 460800；“最高 2000000”是 profile 元数据，不是当前 HIL 吞吐承诺。

### 11.3 BS25、USB 与验证边界

- `bs25` 需要 TypeSix/Brandy 协议，当前串口后端明确标记为 `Unavailable`，不会错误复用 WS63 SEBOOT。
- 所有 profile 的 USB DFU 后端均为 `Unavailable`，包括 BS25 和 BS27A。SEBOOT 枚举中的 `SwitchDfu (0x1E)` 以及 USB VID/PID 设备识别，不代表 DFU 传输链路已经实现。
- `SW39` 与 `generic/auto` 仅为兼容占位，不向 CLI 暴露可用后端。

## 12. 错误处理

常见错误场景：
1. **未收到 ACK**: 重试握手或复位设备
2. **YMODEM 期间收到 NAK**: 重发当前块
3. **CRC 不匹配**: 帧损坏，重发命令
4. **超时**: 设备可能处于错误模式，需要断电重启

## 13. 参考资源

- [HiSpark WS63 Bootloader 源码](https://gitee.com/HiSpark/fbb_ws63/tree/master/src/bootloader)
- [ws63flash 项目](https://github.com/example/ws63flash)
- [fbb_burntool 项目](https://github.com/example/fbb_burntool)
- HiSilicon SDK 文档
