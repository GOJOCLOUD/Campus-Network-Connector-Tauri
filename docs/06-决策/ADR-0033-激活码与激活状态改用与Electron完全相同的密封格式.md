# ADR-0033:激活码与激活状态改用与 Electron **完全相同**的密封格式

- 状态:**已定**(用户 2026-10-26 明确指令:「tauri暂时采用和electron一样的加密方式 激活码」)
- 日期:2026-10-26
- 相关:`docs/00-概览/Electron-对照调研.md` 第四章第 1/2/3 条、ADR-0013(界面层逐字照搬)
- 性质:**激活授权层定稿**(只动 Tauri 侧;Electron 侧一行没改)

---

## 背景

`docs/00-概览/Electron-对照调研.md` 第四章列了三件「还没搬完的」:

| # | 事项 | 当时的状况 |
| --- | --- | --- |
| 1 | 激活码跨版本不通用 | Electron 的 `deviceUuid` 是**落盘随机 UUID**,Tauri 是**机器指纹派生** ⇒ 两边算出来的值不可能相同 ⇒ **同一张码在另一个 App 上会报「设备不匹配」**。而代码注释与安装指南都写着「两边都能用」——**那句话当时是假的** |
| 2 | 激活状态防篡改 | Electron 是 HMAC 封装 + 主副双写 + 时钟回拨检测;Tauri 是**谁都能手改的明文 JSON** |
| 3 | 激活快照缺字段 | Tauri 少了 `firstSeenAt` / `lastSeenAt` / `clockRollbackDetected` |

第 1 条当时写着「需要拍板:改 Electron 对齐派生口径,还是维持现状并改文档口径」。
**用户的指令把方向定下来了:tauri 向 electron 看齐**(不是反过来)。

---

## 决策

### 一、设备 id 改成 Electron 口径:**落盘随机 UUID**

| 口径 | Electron | Tauri(改之前) | Tauri(现在) |
| --- | --- | --- | --- |
| 设备 id | 状态里存一个**随机 UUID** | 机器指纹派生 | **状态里存一个随机 UUID** |
| 激活码里的 `device` | 该 UUID 的前 24 位 hex | 同左(但值不同) | **同左** |

**兼容**:校验时**两个口径都认**(`accepted_device_ids`)——
按旧口径签发的既有码在 Tauri 上仍然有效,**不必作废**。

> ⚠️ **但旧口径不能继续认了** —— 见下面「四·机器指纹原来取错了」。
> 旧口径算出来的「设备 id」在**所有 Mac 上都是同一个值**(那不是设备绑定),
> 继续认它等于「谁拿到那张码谁都能用」。

### 二、本地存储改成和 Electron 同一套:HMAC 信封 + 主副双写

| 项 | Electron | Tauri(现在) |
| --- | --- | --- |
| 主文件 | `~/Library/Application Support/xyw/.license-store` | `<app_data_dir>/.license-store` |
| **共享镜像** | `~/Library/Application Support/.cnc-license/.state` | **同一处** |
| 信封格式 | `{"v":2,"payload":"<base64(状态 JSON)>","mac":"<hex>"}` | **逐字节相同** |
| 密钥 | `sha256("campus-network-connector/offline-state/v2:" + machineHash)` | **同** |
| mac | `HMAC-SHA256(密钥, payload 字节)` 的 hex | **同** |

**共享镜像是「同一张码两边都能用」的关键**:两个 App 各有自己的主文件,但**镜像是同一个文件**。
谁先跑谁生成 UUID 并写进镜像,另一个 App 启动时从镜像里读到**同一个 UUID**。

> 状态 JSON 的**字段名、字段顺序、类型**都必须和 Electron 的
> `normalizeActivationState` 一致 —— 序列化结果逐字节相同,两边才能互相解开。
> Rust 的 `serde` 按**声明顺序**输出字段,所以结构体是照着那个顺序写的。

### 四、机器指纹原来取错了(2026-10-26 实机复核时发现)

装上新版、两个 App 真跑一遍之后发现:**共享状态里两个 App 的 `trialUsed` 不一致**
(Tauri false / Electron true)—— 这说明**两边算出来的机器指纹不一样**。

查下来是 Tauri 的指纹解析**取错了**:

```rust
// 旧实现:从 ""IOPlatformUUID"" 这个**键名**里切
let rest = &text[idx..];              // "IOPlatformUUID" = "D5F65078-…"
let rest2 = &rest[a + 1..];           // IOPlatformUUID" = "D5F65078-…
let uuid = &rest2[..b];               // ← 拿到的是 "IOPlatformUUID" 这个**键名**
```

ioreg 的输出是 `"IOPlatformUUID" = "D5F65078-…"`,值在 `=` **右边**。
旧代码从键名里切 ⇒ 拿到的永远是字面量 `"IOPlatformUUID"`。

后果有两条,都不轻:

1. **旧口径的「设备 id」在所有 Mac 上都是同一个值** ——
   `sha256(salt + ":darwin:IOPlatformUUID")` 是个常数,
   **按它签发的激活码在任何 Mac 上都能用** ⇒ 那根本不是设备绑定。
2. **与 Electron 的算法对不上** ⇒ 共享状态下,
   每个 App 看到对方写的 `machineHash` 都跟自己算的对不上
   ⇒ **互相把对方的试用作废**(`state.machineHash !== machineHash` ⇒ 试用作废)。

**修**:

- 指纹解析拆成 `parse_io_platform_uuid()`(能单测),从 `=` 右边取**值**;
- 状态里的 `machineHash` 与本机不一致的,**不认**(别的机器写的、或旧版本算错的值)
  ⇒ 重新开始,而不是把别人的状态当自己的;
- 旧明文文件迁移时,把 `machineHash` 换成本机的真值。

**因此旧口径不再被接受**:那个值不是设备绑定,留着就是后门。
按旧口径签发的码在 Tauri 上需要**重新激活**。

### 三、快照补齐 + 同口径的状态机

`get_activation_snapshot` 现在与 Electron 版同口径:

- 补 `firstSeenAt` / `lastSeenAt` / `clockRollbackDetected` 三个字段;
- 状态缺 `deviceUuid` / `installId` / `machineHash` 时**自动补齐并落盘**;
- **时钟回拨**(比上次见到的时间早 5 分钟以上)且没用过试用 ⇒ 试用作废;
- **机器指纹变了**(换机/重装)⇒ 试用作废;
- 每 5 分钟才写一次盘,别每秒刷。

### 四、旧明文文件:读一次、迁成密封、然后删掉

以前 Tauri 写的 `activation-state.json` 是明文。现在读到它就**立刻迁成密封信封**,
并把明文文件删掉 —— **以后不再落明文**。

### 五、HMAC 自己实现,不引 `hmac` crate

本机 cargo registry 里**没有** `hmac` 这个包(离线环境拉不到)。
HMAC-SHA256(RFC 2104)就十几行,自己写还能用 **RFC 4231 的标准测试向量**钉死正确性。

---

## 明确的边界

- **只动 Tauri 侧**。Electron 的 `main.js` 一行没改 —— 用户要的是「tauri 向 electron 看齐」。
- **激活码格式没变**:`cs1.<base64url(payload)>.<base64url(ed25519 签名)>`,
  内置公钥与 `product` 口径都和 Electron 相同(本来就一样)。
- **「两种都认」是过渡兼容**,不是长期方案;等既有码都换掉之后可以只留一种。
- **共享镜像是同一个文件** ⇒ 两个 App 同时写时,`lastSeenAt` 这类字段可能互相覆盖 ——
  无害(取最严格的那份),但要知道它不是事务性的。

---

## 影响

| 项 | 之前 | 之后 |
| --- | --- | --- |
| 激活码在 Tauri 上能用吗 | 只认「机器指纹派生」那一种设备 | **两种都认** |
| 同一张码在两个 App 上 | **不能通用**(设备值不同) | **能通用**(共享镜像 ⇒ 同一个设备 UUID) |
| 本地激活状态 | **明文 JSON**,谁都能改 | **HMAC 信封**,改一个字节就解不开 |
| 激活状态文件位置 | `activation-state.json` | `.license-store` + 共享镜像 `.cnc-license/.state` |
| 旧明文文件 | 一直在 | **读一次即迁走并删除** |
| 机器指纹 | **取成了键名** ⇒ 所有 Mac 一样 | **取到 UUID 的值** ⇒ 与 Electron 同口径 |
| 共享状态下两个 App | **互相把对方的试用作废** | 不再互相作废 |
| 快照字段 | 少 3 个 | 与 Electron 一致 |
| 换机/改系统时间 | 不作废试用 | **试用作废**(与 Electron 同口径) |

---

## 验收

- [x] `commands/activation.rs` 新模块:HMAC(自实现)、base64、密封、解封、UUID v4
- [x] **HMAC 用 RFC 4231 的三个标准向量钉死**(用例一/二/三)
- [x] **与 Electron 逐字节一致**:同一份状态,两边算出的信封
      **payload 相同、mac 相同、键序格式相同**(Rust 单测里断言的是 Electron 算出来的 mac)
- [x] **跨实现对拍脚本** `tauri-app/verify-activation-seal.sh`:
      ① 两边信封逐字节相同 ② Rust 封的 Electron 解得开
      ③ Electron 封的 Rust 解得开 ④ 改一个字节 Rust 解不开
      (脚本还会先核对 `electron/main.js` 里那几行还在不在 —— 口径变了会直接报「副本已过期」)
- [x] `cargo test --lib` **68 passed / 0 failed**(原 59,新增 9)
- [x] 旧明文 `activation-state.json` 读一次即迁成密封并删除
- [x] 快照补 `firstSeenAt` / `lastSeenAt` / `clockRollbackDetected`
- [x] 设备 id 为空时**不拿「空串的 sha256 前 24 位」**当通行证(那是个谁都能算出来的固定值)
- [x] **机器指纹解析的 bug 已修**:`parse_io_platform_uuid` 拆出来单测,
      取到的是 UUID 的**值**而不是键名(3 个新用例)
- [x] 状态 `machineHash` 与本机不符的**不认**(别的机器/旧坏值 ⇒ 重新开始)
- [x] 实机复核:两个 App 写出的状态**设备 UUID 一致**、machineHash 一致、
      不会互相把对方的试用作废
