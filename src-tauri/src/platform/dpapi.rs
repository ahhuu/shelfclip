//! Windows DPAPI 当前用户加解密模块（CryptProtectData / CryptUnprotectData）
//!
//! 仅在用户主动 Pin 敏感条目时用于落盘加密，读取解密后通过 Zeroizing<String> 管理并在释放时清零。

use crate::error::AppError;
use windows::Win32::Foundation::{LocalFree, HLOCAL};
use windows::Win32::Security::Cryptography::{
    CryptProtectData, CryptUnprotectData, CRYPTPROTECT_UI_FORBIDDEN, CRYPT_INTEGER_BLOB,
};
use zeroize::{Zeroize, Zeroizing};

/// 应用固定 entropy（绑定到 ShelfClip，避免被无上下文直接解开）
const APP_DPAPI_ENTROPY: &[u8] = b"ShelfClip.DPAPI.v1.LocalUserVault";

/// RFC 4648 标准 Base64 编码表
const BASE64_TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

/// 标准 Base64 编码（零新增依赖）
pub fn base64_encode(input: &[u8]) -> String {
    let mut output = String::with_capacity(((input.len() + 2) / 3) * 4);
    let mut idx = 0usize;
    while idx < input.len() {
        let b0 = input[idx];
        let b1 = if idx + 1 < input.len() { input[idx + 1] } else { 0 };
        let b2 = if idx + 2 < input.len() { input[idx + 2] } else { 0 };

        output.push(BASE64_TABLE[(b0 >> 2) as usize] as char);
        output.push(BASE64_TABLE[(((b0 & 0x03) << 4) | (b1 >> 4)) as usize] as char);
        if idx + 1 < input.len() {
            output.push(BASE64_TABLE[(((b1 & 0x0F) << 2) | (b2 >> 6)) as usize] as char);
        } else {
            output.push('=');
        }
        if idx + 2 < input.len() {
            output.push(BASE64_TABLE[(b2 & 0x3F) as usize] as char);
        } else {
            output.push('=');
        }
        idx += 3;
    }
    output
}

fn decode_base64_char(byte: u8) -> Option<u8> {
    match byte {
        b'A'..=b'Z' => Some(byte - b'A'),
        b'a'..=b'z' => Some(byte - b'a' + 26),
        b'0'..=b'9' => Some(byte - b'0' + 52),
        b'+' => Some(62),
        b'/' => Some(63),
        _ => None,
    }
}

/// 标准 Base64 解码（严格校验字符与长度）
pub fn base64_decode(encoded: &str) -> Result<Vec<u8>, AppError> {
    let bytes = encoded.as_bytes();
    if bytes.is_empty() {
        return Ok(Vec::new());
    }
    if bytes.len() % 4 != 0 {
        return Err(AppError::Crypto("Base64 密文长度不是 4 的倍数".to_string()));
    }

    let mut output = Vec::with_capacity((bytes.len() / 4) * 3);
    for chunk in bytes.chunks_exact(4) {
        let c0 = decode_base64_char(chunk[0])
            .ok_or_else(|| AppError::Crypto("Base64 含非法字符".to_string()))?;
        let c1 = decode_base64_char(chunk[1])
            .ok_or_else(|| AppError::Crypto("Base64 含非法字符".to_string()))?;
        output.push((c0 << 2) | (c1 >> 4));

        if chunk[2] != b'=' {
            let c2 = decode_base64_char(chunk[2])
                .ok_or_else(|| AppError::Crypto("Base64 含非法字符".to_string()))?;
            output.push(((c1 & 0x0F) << 4) | (c2 >> 2));

            if chunk[3] != b'=' {
                let c3 = decode_base64_char(chunk[3])
                    .ok_or_else(|| AppError::Crypto("Base64 含非法字符".to_string()))?;
                output.push(((c2 & 0x03) << 6) | c3);
            }
        } else if chunk[3] != b'=' {
            return Err(AppError::Crypto("Base64 填充符格式错误".to_string()));
        }
    }
    Ok(output)
}

/// 使用当前 Windows 用户凭证加密明文并返回 Base64 密文
pub fn protect_to_base64(plaintext: &str) -> Result<String, AppError> {
    let mut plain_bytes = plaintext.as_bytes().to_vec();
    let in_blob = CRYPT_INTEGER_BLOB {
        cbData: plain_bytes.len() as u32,
        pbData: plain_bytes.as_mut_ptr(),
    };
    let mut entropy_bytes = APP_DPAPI_ENTROPY.to_vec();
    let entropy_blob = CRYPT_INTEGER_BLOB {
        cbData: entropy_bytes.len() as u32,
        pbData: entropy_bytes.as_mut_ptr(),
    };
    let mut out_blob = CRYPT_INTEGER_BLOB::default();

    let call_res = unsafe {
        CryptProtectData(
            &in_blob,
            None,
            Some(&entropy_blob),
            None,
            None,
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut out_blob,
        )
    };
    plain_bytes.zeroize();

    if let Err(err) = call_res {
        return Err(AppError::Crypto(format!("CryptProtectData 失败: {err}")));
    }

    let encoded = unsafe {
        let slice = std::slice::from_raw_parts(out_blob.pbData, out_blob.cbData as usize);
        let b64 = base64_encode(slice);
        let _ = LocalFree(HLOCAL(out_blob.pbData.cast()));
        b64
    };
    Ok(encoded)
}

/// 解密 Base64 密文为可自动清零的明文缓冲
pub fn unprotect_from_base64(ciphertext_b64: &str) -> Result<Zeroizing<String>, AppError> {
    let mut cipher_bytes = base64_decode(ciphertext_b64)?;
    if cipher_bytes.is_empty() {
        return Err(AppError::Crypto("密文为空".to_string()));
    }

    let in_blob = CRYPT_INTEGER_BLOB {
        cbData: cipher_bytes.len() as u32,
        pbData: cipher_bytes.as_mut_ptr(),
    };
    let mut entropy_bytes = APP_DPAPI_ENTROPY.to_vec();
    let entropy_blob = CRYPT_INTEGER_BLOB {
        cbData: entropy_bytes.len() as u32,
        pbData: entropy_bytes.as_mut_ptr(),
    };
    let mut out_blob = CRYPT_INTEGER_BLOB::default();

    let call_res = unsafe {
        CryptUnprotectData(
            &in_blob,
            None,
            Some(&entropy_blob),
            None,
            None,
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut out_blob,
        )
    };

    if let Err(err) = call_res {
        return Err(AppError::Crypto(format!("CryptUnprotectData 失败: {err}")));
    }

    // 先将系统分配的明文缓冲清零再释放，降低内存残留风险
    let result = unsafe {
        let slice = std::slice::from_raw_parts_mut(out_blob.pbData, out_blob.cbData as usize);
        let utf8_res = String::from_utf8(slice.to_vec())
            .map(Zeroizing::new)
            .map_err(|err| AppError::Crypto(format!("解密结果非合法 UTF-8: {err}")));
        slice.zeroize();
        let _ = LocalFree(HLOCAL(out_blob.pbData.cast()));
        utf8_res
    };

    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_base64_roundtrip_lengths() {
        for raw in [b"".as_slice(), b"a", b"ab", b"abc", b"ShelfClip-DPAPI"] {
            let encoded = base64_encode(raw);
            let decoded = base64_decode(&encoded).expect("解码成功");
            assert_eq!(decoded, raw);
        }
        assert!(base64_decode("abc").is_err());
        assert!(base64_decode("ab$=").is_err());
    }

    #[test]
    fn test_dpapi_roundtrip_and_random_salt() {
        for sample in ["", "sk-test-secret-12345", "中文敏感密钥_你好世界🔐"] {
            let c1 = protect_to_base64(sample).expect("首次加密");
            let c2 = protect_to_base64(sample).expect("二次加密");
            assert_ne!(c1, c2);
            let p1 = unprotect_from_base64(&c1).expect("解密 c1");
            let p2 = unprotect_from_base64(&c2).expect("解密 c2");
            assert_eq!(p1.as_str(), sample);
            assert_eq!(p2.as_str(), sample);
        }
    }

    #[test]
    fn test_dpapi_rejects_tampered_ciphertext() {
        let cipher = protect_to_base64("top-secret-token").expect("加密");
        let mut bytes = base64_decode(&cipher).expect("解码");
        let last_idx = bytes.len() - 1;
        bytes[last_idx] ^= 0xFF;
        let tampered = base64_encode(&bytes);
        assert!(unprotect_from_base64(&tampered).is_err());
    }
}
