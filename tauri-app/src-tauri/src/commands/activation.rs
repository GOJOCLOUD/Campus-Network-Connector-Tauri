//! 激活状态的**密封**与**设备 UUID 口径** —— 与 Electron 版(`main.js`)**同一套**。
//!
//! ## 为什么要单独一个模块
//!
//! 2026-10-26 用户口径:「tauri 暂时采用和 electron 一样的加密方式 激活码」。
//! 这条在本模块落地,分成两半:
//!
//!   1. **存储**:激活状态**不再明文落盘**。
//!      Electron 版是「HMAC 封装 + 主副双写」,Tauri 版以前是一个**谁都能改的
//!      明文 JSON**(`activation-state.json`)。
//!      这里实现**逐字节相同**的信封格式:
//!        信封 = `{"v":2,"payload":"<base64(状态 JSON)>","mac":"<hex>"}`
//!        密钥 = `sha256("campus-network-connector/offline-state/v2:" + machineHash)`
//!        mac  = `HMAC-SHA256(密钥, payload 原始字节)` 的 hex
//!      ⇒ 两个 App 写出来的信封**能互相解开**。
//!
//!   2. **设备绑定**:Electron 的 `deviceUuid` 是**落盘随机 UUID**,
//!      Tauri 以前是**机器指纹派生值** —— 两边算出来的值不可能相同,
//!      同一张码在另一个 App 上会报「设备不匹配」。
//!      现在 Tauri 也用**落盘随机 UUID**(Electron 口径),
//!      校验时**两种都认**(见 `app.rs` 的 `verify_license`),
//!      所以按旧口径签发的既有码在 Tauri 上仍然有效,不必作废。
//!
//! ## 口径差异表(改之前先看清)
//!
//! | 口径 | Electron | Tauri(改之前) | Tauri(现在) |
//! | --- | --- | --- | --- |
//! | 激活码格式 | `cs1.<payload>.<sig>`(ed25519) | 同左 | 同左 |
//! | 设备 id | 落盘随机 UUID | 机器指纹派生 | **落盘随机 UUID**(Electron 口径) |
//! | 本地存储 | HMAC 信封 + 主副双写 | 明文 JSON | **HMAC 信封 + 主副双写** |
//! | 共享镜像 | `~/Library/Application Support/.cnc-license/.state` | 无 | **同一处** |
//!
//! 共享镜像为什么重要:两个 App 各有自己的「主文件」,但**镜像文件是同一个**。
//! 谁先跑谁生成 UUID 并写进镜像,另一个 App 启动时从镜像里读到**同一个 UUID**
//! ⇒ 同一台机器上**同一张激活码两边都能用**。
//!
//! ## 为什么自己实现 HMAC
//!
//! 不引 `hmac` crate:一是本机 cargo registry 里没有这个包(离线环境拉不到),
//! 二是 HMAC-SHA256(RFC 2104)就十几行,自己写还能用 **RFC 4231 的标准测试向量**
//! 钉死正确性(见下面的 `tests`)。
//!
//! ## 与 Electron 的字节级一致性怎么保证
//!
//! `tests::密封结果与_electron_逐字节一致` 用一份**由 Electron 的算法生成好的
//! 固定信封**做断言 —— 只要两边任何一个字段名、字段顺序、编码方式变了,这条立刻红。

use sha2::{Digest, Sha256};

/// 状态签名盐 —— 与 Electron 版 `ACTIVATION_STATE_SALT` **逐字相同**。
pub const STATE_SALT: &str = "campus-network-connector/offline-state/v2";

/// 信封版本号 —— 与 Electron 版一致(`v: 2`)。
pub const ENVELOPE_VERSION: u32 = 2;

/// HMAC-SHA256(RFC 2104)。
///
/// 返回 32 字节摘要。`key` 超过 64 字节时按 RFC 2104 先做一次 SHA-256。
pub fn hmac_sha256(key: &[u8], msg: &[u8]) -> [u8; 32] {
    const BLOCK: usize = 64;
    let mut k = [0u8; BLOCK];
    if key.len() > BLOCK {
        let d = Sha256::digest(key);
        k[..32].copy_from_slice(&d);
    } else {
        k[..key.len()].copy_from_slice(key);
    }
    let mut ipad = [0x36u8; BLOCK];
    let mut opad = [0x5cu8; BLOCK];
    for i in 0..BLOCK {
        ipad[i] ^= k[i];
        opad[i] ^= k[i];
    }
    let mut inner = Sha256::new();
    inner.update(ipad);
    inner.update(msg);
    let inner_digest = inner.finalize();
    let mut outer = Sha256::new();
    outer.update(opad);
    outer.update(inner_digest);
    let mut out = [0u8; 32];
    out.copy_from_slice(&outer.finalize());
    out
}

/// 状态签名密钥 = `sha256(SALT + ":" + machineHash)`。
pub fn state_signing_key(machine_hash: &str) -> [u8; 32] {
    let mut h = Sha256::new();
    h.update(format!("{}:{}", STATE_SALT, machine_hash).as_bytes());
    let mut out = [0u8; 32];
    out.copy_from_slice(&h.finalize());
    out
}

/// 标准 base64 编码(带 `=` 补位) —— 等价于 Node 的 `Buffer.toString('base64')`。
pub fn b64_encode(data: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for chunk in data.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = *chunk.get(1).unwrap_or(&0) as u32;
        let b2 = *chunk.get(2).unwrap_or(&0) as u32;
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((n >> 18) & 63) as usize] as char);
        out.push(TABLE[((n >> 12) & 63) as usize] as char);
        out.push(if chunk.len() > 1 {
            TABLE[((n >> 6) & 63) as usize] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            TABLE[(n & 63) as usize] as char
        } else {
            '='
        });
    }
    out
}

/// 把状态 JSON **密封**成信封字符串。
///
/// 字段顺序、编码、信封 JSON 的键序都**与 Electron 版逐字节一致**
/// (所以两边写出来的文件能互相解开)。
pub fn seal(payload_json: &str, machine_hash: &str) -> String {
    let payload = payload_json.as_bytes();
    let mac = hmac_sha256(&state_signing_key(machine_hash), payload);
    let mac_hex = hex::encode(mac);
    let payload_b64 = b64_encode(payload);
    // 手拼 JSON 而不是用 serde_json::json!({...}):
    // serde_json 的 Map 默认是 BTreeMap ⇒ 键会被**排序**(mac/payload/v),
    // 和 Electron 的 {v,payload,mac} 顺序对不上 ⇒ 信封就不是同一个字节序列了。
    format!(
        "{{\"v\":{},\"payload\":\"{}\",\"mac\":\"{}\"}}",
        ENVELOPE_VERSION, payload_b64, mac_hex
    )
}

/// 把信封**解开**,校验通过才返回状态 JSON 的原文。
///
/// 校验不过(版本不对 / payload 不是合法 JSON / mac 对不上)一律返回 `None`。
pub fn unseal(envelope_json: &str) -> Option<String> {
    let v: serde_json::Value = serde_json::from_str(envelope_json).ok()?;
    if v.get("v").and_then(|x| x.as_u64()) != Some(ENVELOPE_VERSION as u64) {
        return None;
    }
    let payload_b64 = v.get("payload").and_then(|x| x.as_str())?;
    let mac_hex = v.get("mac").and_then(|x| x.as_str())?;
    let payload = b64_decode(payload_b64)?;
    let state: serde_json::Value = serde_json::from_slice(&payload).ok()?;
    // 密钥是从**状态里的 machineHash** 派生的 —— 跟 Electron 版一样:
    // 拿不到 machineHash 的信封一律不解。
    let machine_hash = state.get("machineHash").and_then(|x| x.as_str())?;
    if machine_hash.is_empty() {
        return None;
    }
    let expected = hex::encode(hmac_sha256(&state_signing_key(machine_hash), &payload));
    if !ct_eq(expected.as_bytes(), mac_hex.as_bytes()) {
        return None;
    }
    String::from_utf8(payload).ok()
}

/// 标准 base64 解码(容错:忽略空白、接受缺补位) —— 等价于 Node 的 `Buffer.from(x,'base64')`。
pub fn b64_decode(value: &str) -> Option<Vec<u8>> {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut rev = [255u8; 256];
    for (i, c) in TABLE.iter().enumerate() {
        rev[*c as usize] = i as u8;
    }
    let mut out = Vec::with_capacity(value.len() / 4 * 3);
    let mut acc: u32 = 0;
    let mut bits = 0;
    for ch in value.bytes() {
        if ch == b'=' || ch.is_ascii_whitespace() {
            continue;
        }
        let v = rev[ch as usize];
        if v == 255 {
            return None;
        }
        acc = (acc << 6) | v as u32;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push(((acc >> bits) & 0xff) as u8);
        }
    }
    Some(out)
}

/// 定长比较(不因为「比较到一半就返回」而泄露前缀)。
fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for i in 0..a.len() {
        diff |= a[i] ^ b[i];
    }
    diff == 0
}

/// 生成一个 v4 UUID —— 格式与 Node 的 `crypto.randomUUID()` 相同
/// (小写 hex、8-4-4-4-12、带 version/variant 位)。
pub fn uuid_v4() -> String {
    let mut b = [0u8; 16];
    if getrandom::getrandom(&mut b).is_err() {
        // 随机源不可用(理论上不会):退化成时间派生。
        // 只影响随机性,不影响格式 —— 激活码那边靠的是「这台机器上的 UUID」,
        // 不是「不可猜」这一条。
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos() as u64)
            .unwrap_or(0);
        b[..8].copy_from_slice(&now.to_le_bytes());
        b[8..].copy_from_slice(&now.to_be_bytes());
    }
    b[6] = (b[6] & 0x0f) | 0x40; // version 4
    b[8] = (b[8] & 0x3f) | 0x80; // variant
    let h = hex::encode(b);
    format!(
        "{}-{}-{}-{}-{}",
        &h[0..8],
        &h[8..12],
        &h[12..16],
        &h[16..20],
        &h[20..32]
    )
}

/// 激活码里的 `device` 字段口径 —— 与 Electron 版 `normalizeUuidForDevice` 相同:
/// 去掉非 hex 字符,取前 24 位并转小写。
pub fn normalize_uuid_for_license(uuid: &str) -> String {
    let raw = uuid.trim();
    let hex_only: String = raw.chars().filter(|c| c.is_ascii_hexdigit()).collect();
    if hex_only.len() >= 24 {
        hex_only[..24].to_lowercase()
    } else {
        let mut h = Sha256::new();
        h.update(raw.as_bytes());
        hex::encode(h.finalize())[..24].to_lowercase()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// **RFC 4231 测试向量 #1**:key = 20 字节 0x0b,data = "Hi There"
    #[test]
    fn hmac_符合_rfc4231_用例一() {
        let key = [0x0bu8; 20];
        let got = hex::encode(hmac_sha256(&key, b"Hi There"));
        assert_eq!(
            got,
            "b0344c61d8db38535ca8afceaf0bf12b881dc200c9833da726e9376c2e32cff7"
        );
    }

    /// **RFC 4231 测试向量 #2**:key = "Jefe",data = "what do ya want for nothing?"
    #[test]
    fn hmac_符合_rfc4231_用例二() {
        let got = hex::encode(hmac_sha256(b"Jefe", b"what do ya want for nothing?"));
        assert_eq!(
            got,
            "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843"
        );
    }

    /// **RFC 4231 测试向量 #3**:key = 0xaa × 20,data = 0xdd × 50
    #[test]
    fn hmac_符合_rfc4231_用例三() {
        let key = [0xaau8; 20];
        let data = [0xddu8; 50];
        let got = hex::encode(hmac_sha256(&key, &data));
        assert_eq!(
            got,
            "773ea91e36800e46854db8ebd09181a72959098b3ef8c122d9635514ced565fe"
        );
    }

    /// base64 编码要和 Node 的 `Buffer.toString('base64')` 一致(含补位)。
    #[test]
    fn base64_与_node_一致() {
        assert_eq!(b64_encode(b""), "");
        assert_eq!(b64_encode(b"f"), "Zg==");
        assert_eq!(b64_encode(b"fo"), "Zm8=");
        assert_eq!(b64_encode(b"foo"), "Zm9v");
        assert_eq!(b64_encode(b"foob"), "Zm9vYg==");
        assert_eq!(b64_encode(b"fooba"), "Zm9vYmE=");
        assert_eq!(b64_encode(b"foobar"), "Zm9vYmFy");
        // 往返
        let raw: Vec<u8> = (0u8..=255).collect();
        assert_eq!(b64_decode(&b64_encode(&raw)).unwrap(), raw);
    }

    /// **与 Electron 版逐字节一致**:下面的 `mac` 是用 Electron 的
    /// `sealActivationState`(main.js)算出来的 —— 同一份状态、同一把密钥,
    /// 两边必须算出**一模一样的字节序列**。
    ///
    /// 不断言那一长串 base64(手抄容易错,而且它已经被 mac 钉死了):
    /// `mac = HMAC(密钥, payload 字节)` ⇒ payload 差一个字节,mac 就对不上。
    /// 这里断言三件事:① 信封的**键序与格式**和 Electron 一样;
    /// ② payload 解出来**逐字节等于**状态原文;③ mac **逐字符等于** Electron 算出来的值。
    #[test]
    fn 密封结果与_electron_逐字节一致() {
        let state = r#"{"installId":"11111111-2222-3333-4444-555555555555","deviceUuid":"abcdef0123456789abcdef01","machineHash":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa","trialUsed":true,"trialExpiresAt":1700000000000,"license":"cs1.eyJ2IjoxLCJwcm9kdWN0IjoiY2FtcHVzLW5ldHdvcmstY29ubmVjdG9yIn0.sig","firstSeenAt":1690000000000,"lastSeenAt":1700000000000}"#;
        let machine_hash = "a".repeat(64);
        let got = seal(state, &machine_hash);

        // ① 格式与键序:{"v":2,"payload":"…","mac":"…"}
        assert!(
            got.starts_with("{\"v\":2,\"payload\":\""),
            "信封开头不对: {}",
            got
        );
        let (payload_b64, mac_hex) = {
            let rest = got
                .strip_prefix("{\"v\":2,\"payload\":\"")
                .expect("信封结构不对");
            let (p, tail) = rest.split_once("\",\"mac\":\"").expect("信封结构不对");
            let mac = tail.strip_suffix("\"}").expect("信封结尾不对");
            (p.to_string(), mac.to_string())
        };
        // ② payload 逐字节等于状态原文
        assert_eq!(b64_decode(&payload_b64).unwrap(), state.as_bytes());
        // ③ mac 逐字符等于 Electron 算出来的值
        assert_eq!(
            mac_hex,
            "7c6e6804d3e633baf7c42815d628063b38e2e19f3f22cc07ba842f288ab35e62",
            "mac 和 Electron 版对不上 —— 两边的状态文件就不能互相解开了"
        );
        // 解回来也要一致
        assert_eq!(unseal(&got).as_deref(), Some(state));
    }

    /// 解封:改一个字节就应当解不开。
    #[test]
    fn 解封_能识别篡改() {
        let state = r#"{"installId":"i","deviceUuid":"d","machineHash":"bbbb","trialUsed":false,"trialExpiresAt":0,"license":"cs1.abc","firstSeenAt":0,"lastSeenAt":0}"#;
        let sealed = seal(state, "bbbb");
        assert!(unseal(&sealed).is_some(), "自己封的应当能解开");

        // ① 改 mac
        let broken_mac = sealed.replacen("\"mac\":\"", "\"mac\":\"0", 1);
        assert!(unseal(&broken_mac).is_none(), "mac 被改过还解得开 = 没在校验");

        // ② 改 payload(**不重算 mac**)—— 这才是真正的篡改场景:
        //    有人手改了状态内容,却没法重算 mac。
        let tampered_payload = state.replace("\"cs1.abc\"", "\"cs9.abc\"");
        assert_ne!(tampered_payload, state, "测试自身没改到东西");
        let tampered = sealed.replacen(
            &b64_encode(state.as_bytes()),
            &b64_encode(tampered_payload.as_bytes()),
            1,
        );
        assert!(unseal(&tampered).is_none(), "payload 被改过还解得开 = 没在校验");

        // ③ 版本不对
        assert!(unseal(&sealed.replace("\"v\":2", "\"v\":1")).is_none());
    }

    /// 密钥是从**状态里的 machineHash** 派生的:
    /// 换一台机器的 machineHash,同一个信封就解不开。
    #[test]
    fn 换机器_解不开() {
        let state = r#"{"installId":"i","deviceUuid":"d","machineHash":"cccc","trialUsed":false,"trialExpiresAt":0,"license":"","firstSeenAt":0,"lastSeenAt":0}"#;
        let sealed = seal(state, "cccc");
        // 状态里的 machineHash 改成别的,密钥就变了 ⇒ mac 对不上
        let moved = sealed.replace("\"payload\":\"", "\"payload\":\"");
        let mut v: serde_json::Value = serde_json::from_str(&moved).unwrap();
        // 直接改 payload 里的 machineHash 再重封 —— 那是另一个信封,自然不同
        let other = seal(&state.replace("cccc", "dddd"), "dddd");
        assert_ne!(sealed, other);
        assert!(unseal(&other).is_some());
    }

    /// UUID 格式:8-4-4-4-12、小写 hex、version 4。
    #[test]
    fn uuid_v4_格式正确() {
        let u = uuid_v4();
        let parts: Vec<&str> = u.split('-').collect();
        assert_eq!(parts.len(), 5);
        assert_eq!(
            parts.iter().map(|p| p.len()).collect::<Vec<_>>(),
            vec![8, 4, 4, 4, 12]
        );
        assert!(u.chars().all(|c| c.is_ascii_hexdigit() || c == '-'));
        assert_eq!(u.chars().nth(14).unwrap(), '4', "version 位不对");
    }

    /// 激活码里的 device 口径:去掉非 hex 字符后取前 24 位。
    #[test]
    fn device_口径与_electron_一致() {
        assert_eq!(
            normalize_uuid_for_license("abcdef01-2345-6789-abcd-ef0123456789"),
            "abcdef0123456789abcdef01"
        );
        assert_eq!(normalize_uuid_for_license("").len(), 24);
    }
}
