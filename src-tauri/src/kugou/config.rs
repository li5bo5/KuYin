use num_bigint::BigUint;
use uuid::Uuid;

pub const LITE_APPID: &str = "3116";
pub const LITE_CLIENTVER: &str = "11440";
pub const SRCAPPID: &str = "2919";
pub const SERVER_DEV: &str = "KuYin";
pub const WX_LITE_APPID: &str = "wx72b795aca60ad321";
pub const WX_LITE_SECRET: &str = "33e486041e5e25729a4e3d2da7502f9a";

pub fn generate_guid() -> String {
    Uuid::new_v4().to_string()
}

pub fn generate_mac() -> String {
    let b = Uuid::new_v4().into_bytes();
    format!(
        "{:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x}",
        b[0] & 0xfe,
        b[1],
        b[2],
        b[3],
        b[4],
        b[5]
    )
}

pub fn random_alnum_lower(len: usize) -> String {
    const CHARSET: &[u8] = b"0123456789abcdefghijklmnopqrstuvwxyz";
    let mut out = String::with_capacity(len);
    while out.len() < len {
        let bytes = Uuid::new_v4().into_bytes();
        for b in bytes {
            if out.len() >= len {
                break;
            }
            let idx = (b as usize) % CHARSET.len();
            out.push(CHARSET[idx] as char);
        }
    }
    out
}

pub fn calculate_mid(guid: &str) -> String {
    let hex_str = super::crypto::md5_hex(guid.as_bytes());
    if let Some(biguint) = BigUint::parse_bytes(hex_str.as_bytes(), 16) {
        biguint.to_str_radix(10)
    } else {
        "0".to_string()
    }
}
