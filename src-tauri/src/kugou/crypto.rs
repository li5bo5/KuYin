use std::collections::BTreeMap;
use std::io::Read;
use std::sync::OnceLock;

use aes::{Aes128, Aes256};
use base64::prelude::*;
use cbc::cipher::{block_padding::Pkcs7, BlockDecryptMut, BlockEncryptMut, KeyIvInit};
use flate2::read::ZlibDecoder;
use md5::{Digest, Md5};
use num_bigint::BigUint;
use sha1::Sha1;
use uuid::Uuid;

use super::config::{random_alnum_lower, LITE_APPID, LITE_CLIENTVER};

pub const ANDROID_SALT: &str = "LnT6xpN3khm36zse0QzvmgTZ3waWdRSA";
pub const WEB_SALT: &str = "NVPh5oo715z5DIWAeQlhMDsWXXQV4hwt";
pub const KRC_XOR_KEY: [u8; 16] = [
    64, 71, 97, 119, 94, 50, 116, 71, 81, 54, 49, 45, 206, 210, 110, 105,
];

const LITE_RSA_KEY_LEN: usize = 128;
const LITE_RSA_SPKI_B64: &str = "\
MIGfMA0GCSqGSIb3DQEBAQUAA4GNADCBiQKBgQDECi0Np2UR87scwrvTr72L6oO0\
1rBbbBPriSDFPxr3Z5syug0O24QyQO8bg27+0+4kBzTBTBOZ/WWU0WryL1JSXRTX\
LgFVxtzIY41Pe7lPOgsfTCn5kZcvKhYKJesKnnJDNr5/abvTGf+rHG3YRwsCHcQ0\
8/q6ifSioBszvb3QiwIDAQAB";

static LITE_RSA_PUB: OnceLock<(BigUint, BigUint)> = OnceLock::new();

type Aes128CbcEnc = cbc::Encryptor<Aes128>;
type Aes128CbcDec = cbc::Decryptor<Aes128>;
type Aes256CbcEnc = cbc::Encryptor<Aes256>;
type Aes256CbcDec = cbc::Decryptor<Aes256>;

pub fn bytes_to_hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        use std::fmt::Write;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

pub fn hex_to_bytes(hex: &str) -> Result<Vec<u8>, String> {
    let clean = hex.trim();
    if clean.len() % 2 != 0 {
        return Err("十六进制字符串长度必须为偶数".to_string());
    }
    let mut out = Vec::with_capacity(clean.len() / 2);
    for i in (0..clean.len()).step_by(2) {
        let byte = u8::from_str_radix(&clean[i..i + 2], 16)
            .map_err(|e| format!("十六进制解析失败: {e}"))?;
        out.push(byte);
    }
    Ok(out)
}

pub fn md5_hex<T: AsRef<[u8]>>(data: T) -> String {
    let mut hasher = Md5::new();
    hasher.update(data);
    bytes_to_hex(&hasher.finalize())
}

pub fn sha1_hex<T: AsRef<[u8]>>(data: T) -> String {
    let mut hasher = Sha1::new();
    hasher.update(data);
    bytes_to_hex(&hasher.finalize())
}

fn signature_params_with_salt(
    params: &BTreeMap<String, String>,
    body_str: Option<&str>,
    salt: &str,
) -> String {
    let mut sorted_str = String::new();
    for (k, v) in params {
        sorted_str.push_str(k);
        sorted_str.push('=');
        sorted_str.push_str(v);
    }
    let body = body_str.unwrap_or("");
    let payload = format!("{salt}{sorted_str}{body}{salt}");
    md5_hex(payload.as_bytes())
}

pub fn signature_android_params(params: &BTreeMap<String, String>, body_str: Option<&str>) -> String {
    signature_params_with_salt(params, body_str, ANDROID_SALT)
}

pub fn signature_web_params(params: &BTreeMap<String, String>, body_str: Option<&str>) -> String {
    signature_params_with_salt(params, body_str, WEB_SALT)
}

pub fn sign_key(hash: &str, mid: &str, userid: &str, appid: &str) -> String {
    let uid = if userid.is_empty() { "0" } else { userid };
    let salt = "185672dd44712f60bb1736df5a377e82";
    let payload = format!("{hash}{salt}{appid}{mid}{uid}");
    md5_hex(payload.as_bytes())
}

pub fn sign_params_key(data: &str) -> String {
    let payload = format!("{LITE_APPID}{ANDROID_SALT}{LITE_CLIENTVER}{data}");
    md5_hex(payload.as_bytes())
}

pub fn aes256_cbc_encrypt_hex(plain: &[u8], key32: &[u8], iv16: &[u8]) -> Result<String, String> {
    let enc = Aes256CbcEnc::new_from_slices(key32, iv16)
        .map_err(|e| format!("初始化 AES-256-CBC 加密器失败: {e:?}"))?;
    let mut buf = vec![0u8; plain.len() + 16];
    let ct = enc
        .encrypt_padded_b2b_mut::<Pkcs7>(plain, &mut buf)
        .map_err(|e| format!("AES-256-CBC 填充加密失败: {e:?}"))?;
    Ok(bytes_to_hex(ct))
}

pub fn crypto_aes_encrypt_auto(plain: &str) -> Result<(String, String), String> {
    let temp_key = random_alnum_lower(16);
    let key_md5 = md5_hex(temp_key.as_bytes());
    let iv = &key_md5[16..32];
    let cipher_hex = aes256_cbc_encrypt_hex(plain.as_bytes(), key_md5.as_bytes(), iv.as_bytes())?;
    Ok((cipher_hex, temp_key))
}

pub fn crypto_aes_decrypt(cipher_hex: &str, temp_key: &str) -> Result<String, String> {
    let key_md5 = md5_hex(temp_key.as_bytes());
    let iv = &key_md5[16..32];
    let mut ct_buf = hex_to_bytes(cipher_hex)?;
    let dec = Aes256CbcDec::new_from_slices(key_md5.as_bytes(), iv.as_bytes())
        .map_err(|e| format!("初始化 AES-256-CBC 解密器失败: {e:?}"))?;
    let pt = dec
        .decrypt_padded_mut::<Pkcs7>(&mut ct_buf)
        .map_err(|e| format!("AES-256-CBC 解密失败: {e:?}"))?;
    String::from_utf8(pt.to_vec()).map_err(|e| format!("UTF-8 解析失败: {e}"))
}

pub fn playlist_aes_encrypt(plain: &str) -> Result<(String, String), String> {
    let key6 = random_alnum_lower(6);
    let md5_str = md5_hex(key6.as_bytes());
    let enc_key = &md5_str[0..16];
    let iv = &md5_str[16..32];

    let enc = Aes128CbcEnc::new_from_slices(enc_key.as_bytes(), iv.as_bytes())
        .map_err(|e| format!("初始化 AES-128-CBC 失败: {e:?}"))?;
    let mut buf = vec![0u8; plain.len() + 16];
    let ct = enc
        .encrypt_padded_b2b_mut::<Pkcs7>(plain.as_bytes(), &mut buf)
        .map_err(|e| format!("AES-128-CBC 加密失败: {e:?}"))?;
    Ok((BASE64_STANDARD.encode(ct), key6))
}

pub fn playlist_aes_decrypt_bytes(cipher_bytes: &[u8], key6: &str) -> Result<String, String> {
    let md5_str = md5_hex(key6.as_bytes());
    let dec_key = &md5_str[0..16];
    let iv = &md5_str[16..32];

    let mut buf = cipher_bytes.to_vec();
    let dec = Aes128CbcDec::new_from_slices(dec_key.as_bytes(), iv.as_bytes())
        .map_err(|e| format!("初始化 AES-128-CBC 解密器失败: {e:?}"))?;
    let pt = dec
        .decrypt_padded_mut::<Pkcs7>(&mut buf)
        .map_err(|e| format!("解密设备注册响应失败: {e:?}"))?;
    String::from_utf8(pt.to_vec()).map_err(|e| format!("UTF-8 转换失败: {e}"))
}

fn lite_rsa_components() -> Result<&'static (BigUint, BigUint), String> {
    if let Some(cached) = LITE_RSA_PUB.get() {
        return Ok(cached);
    }
    let der = BASE64_STANDARD
        .decode(LITE_RSA_SPKI_B64)
        .map_err(|e| format!("解码概念版 RSA 公钥失败: {e:?}"))?;
    if der.len() != 162 || der[157..162] != [0x02, 0x03, 0x01, 0x00, 0x01] {
        return Err("概念版 RSA 公钥结构校验失败".to_string());
    }
    let n = BigUint::from_bytes_be(&der[29..29 + LITE_RSA_KEY_LEN]);
    let e = BigUint::from(65537u32);
    let _ = LITE_RSA_PUB.set((n, e));
    LITE_RSA_PUB
        .get()
        .ok_or_else(|| "缓存概念版 RSA 公钥失败".to_string())
}

fn rsa_modpow_hex(block: &[u8]) -> Result<String, String> {
    let (n, e) = lite_rsa_components()?;
    let m = BigUint::from_bytes_be(block);
    let c = m.modpow(e, n);
    let c_bytes = c.to_bytes_be();
    if c_bytes.len() < LITE_RSA_KEY_LEN {
        let mut padded = vec![0u8; LITE_RSA_KEY_LEN];
        let offset = LITE_RSA_KEY_LEN - c_bytes.len();
        padded[offset..].copy_from_slice(&c_bytes);
        Ok(bytes_to_hex(&padded))
    } else {
        Ok(bytes_to_hex(&c_bytes))
    }
}

// 酷狗概念版私有 Raw RSA（右侧零字节填充，不可替换为标准 PKCS#1 v1.5）
pub fn crypto_rsa_encrypt_lite(plain: &str) -> Result<String, String> {
    let raw = plain.as_bytes();
    if raw.len() > LITE_RSA_KEY_LEN {
        return Err("RSA 明文长度超出密钥块上限".to_string());
    }
    let mut padded = [0u8; LITE_RSA_KEY_LEN];
    padded[..raw.len()].copy_from_slice(raw);
    rsa_modpow_hex(&padded)
}

pub fn rsa_encrypt_pkcs1_v15_lite(plain: &str) -> Result<String, String> {
    let raw = plain.as_bytes();
    if raw.len() + 11 > LITE_RSA_KEY_LEN {
        return Err("PKCS1v15 明文过长".to_string());
    }

    let ps_len = LITE_RSA_KEY_LEN - raw.len() - 3;
    let mut em = Vec::with_capacity(LITE_RSA_KEY_LEN);
    em.push(0x00);
    em.push(0x02);

    while em.len() < 2 + ps_len {
        for b in Uuid::new_v4().into_bytes() {
            if b != 0 && em.len() < 2 + ps_len {
                em.push(b);
            }
        }
    }
    em.push(0x00);
    em.extend_from_slice(raw);
    rsa_modpow_hex(&em)
}

pub fn decode_krc_lyrics(base64_str: &str) -> Result<String, String> {
    let raw_bytes = BASE64_STANDARD
        .decode(base64_str.trim())
        .map_err(|e| format!("歌词 Base64 解码失败: {e:?}"))?;

    if raw_bytes.len() < 4 {
        return Err("歌词字节长度过短".to_string());
    }

    if &raw_bytes[0..4] != b"krc1" {
        return String::from_utf8(raw_bytes)
            .map_err(|e| format!("非 KRC 格式歌词 UTF-8 解析失败: {e}"));
    }

    let mut decrypted: Vec<u8> = raw_bytes[4..].to_vec();
    for (i, byte) in decrypted.iter_mut().enumerate() {
        *byte ^= KRC_XOR_KEY[i % 16];
    }

    const MAX_LYRIC_BYTES: u64 = 512 * 1024;
    let decoder = ZlibDecoder::new(&decrypted[..]);
    let mut limited = decoder.take(MAX_LYRIC_BYTES + 1);
    let mut uncompressed = String::new();
    limited
        .read_to_string(&mut uncompressed)
        .map_err(|e| format!("Zlib 解压 KRC 失败: {e:?}"))?;
    if uncompressed.len() as u64 > MAX_LYRIC_BYTES {
        return Err("歌词解压体积超出安全上限".to_string());
    }

    Ok(clean_krc_to_lrc(&uncompressed))
}

fn clean_krc_to_lrc(krc_content: &str) -> String {
    let mut lines = Vec::new();
    for line in krc_content.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }

        if line.starts_with("[ti:")
            || line.starts_with("[ar:")
            || line.starts_with("[al:")
            || line.starts_with("[offset:")
        {
            lines.push(line.to_string());
            continue;
        }

        // 时间轴行格式：[start_ms,duration_ms]<offset,dur,0>字...
        if let Some(bracket_end) = line.find(']') {
            if line.starts_with('[') && bracket_end > 1 {
                let time_part = &line[1..bracket_end];
                if let Some(comma_pos) = time_part.find(',') {
                    if let Ok(start_ms) = time_part[..comma_pos].parse::<u64>() {
                        let total_secs = start_ms / 1000;
                        let mins = total_secs / 60;
                        let secs = total_secs % 60;
                        let centis = (start_ms % 1000) / 10;
                        let standard_time = format!("[{mins:02}:{secs:02}.{centis:02}]");

                        let raw_text = &line[bracket_end + 1..];
                        let mut pure_text = String::with_capacity(raw_text.len());
                        let mut in_tag = false;
                        for ch in raw_text.chars() {
                            if ch == '<' {
                                in_tag = true;
                            } else if ch == '>' {
                                in_tag = false;
                            } else if !in_tag {
                                pure_text.push(ch);
                            }
                        }

                        if !pure_text.trim().is_empty() {
                            lines.push(format!("{standard_time}{pure_text}"));
                        }
                    }
                }
            }
        }
    }

    if lines.is_empty() {
        krc_content.to_string()
    } else {
        lines.join("\n")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_lite_rsa_pem_and_encrypt() {
        let raw_cipher = crypto_rsa_encrypt_lite(r#"{"clienttime":1700000000,"token":"abc"}"#)
            .expect("概念版 Raw RSA 加密不应失败");
        assert_eq!(raw_cipher.len(), 256);

        let pkcs1_cipher = rsa_encrypt_pkcs1_v15_lite(r#"{"aes":"123456","uid":1,"token":"t"}"#)
            .expect("概念版 PKCS1v15 RSA 加密不应失败");
        assert_eq!(pkcs1_cipher.len(), 256);
    }
}
