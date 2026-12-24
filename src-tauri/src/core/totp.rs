use std::time::{SystemTime, UNIX_EPOCH};

use hmac::{Hmac, Mac};
use sha1::Sha1;
use sha2::{Sha256, Sha512};

use crate::error::{AppError, AppResult};
use crate::models::TotpCodeResult;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TotpAlgorithm {
    Sha1,
    Sha256,
    Sha512,
}

#[derive(Debug, Clone)]
struct ParsedTotpSpec {
    secret: Vec<u8>,
    digits: u32,
    period: u64,
    algorithm: TotpAlgorithm,
}

/// Computes an offline RFC 6238 TOTP code from a raw Base32 secret or an `otpauth://totp/...` URI.
pub fn compute_current_totp(raw_input: &str) -> AppResult<TotpCodeResult> {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|_| AppError::InvalidInput("系统时钟早于 UNIX 纪元".to_owned()))?
        .as_secs();
    compute_totp_at(raw_input, now)
}

pub fn compute_totp_at(raw_input: &str, unix_seconds: u64) -> AppResult<TotpCodeResult> {
    let spec = parse_totp_input(raw_input)?;
    let counter = unix_seconds / spec.period;
    let remaining_seconds = spec.period - (unix_seconds % spec.period);
    let code = generate_hotp(&spec.secret, counter, spec.digits, spec.algorithm)?;
    Ok(TotpCodeResult {
        code,
        remaining_seconds,
        period: spec.period,
    })
}

fn parse_totp_input(raw_input: &str) -> AppResult<ParsedTotpSpec> {
    let trimmed = raw_input.trim();
    if trimmed.is_empty() {
        return Err(AppError::InvalidInput("2FA 秘钥不能为空".to_owned()));
    }

    if trimmed.to_ascii_lowercase().starts_with("otpauth://") {
        let query = trimmed
            .split_once('?')
            .map(|(_, q)| q)
            .ok_or_else(|| AppError::InvalidInput("otpauth 链接缺少参数".to_owned()))?;

        let mut secret_str = None;
        let mut digits: u32 = 6;
        let mut period: u64 = 30;
        let mut algorithm = TotpAlgorithm::Sha1;

        for pair in query.split('&') {
            if let Some((k, v)) = pair.split_once('=') {
                match k.to_ascii_lowercase().as_str() {
                    "secret" => secret_str = Some(v),
                    "digits" => {
                        if let Ok(d) = v.parse::<u32>() {
                            if (6..=8).contains(&d) {
                                digits = d;
                            }
                        }
                    }
                    "period" => {
                        if let Ok(p) = v.parse::<u64>() {
                            if p > 0 {
                                period = p;
                            }
                        }
                    }
                    "algorithm" => {
                        algorithm = match v.to_ascii_uppercase().as_str() {
                            "SHA256" => TotpAlgorithm::Sha256,
                            "SHA512" => TotpAlgorithm::Sha512,
                            _ => TotpAlgorithm::Sha1,
                        };
                    }
                    _ => {}
                }
            }
        }

        let raw_secret = secret_str
            .ok_or_else(|| AppError::InvalidInput("otpauth 链接缺少 secret 参数".to_owned()))?;
        let secret = decode_base32(raw_secret)?;
        return Ok(ParsedTotpSpec {
            secret,
            digits,
            period,
            algorithm,
        });
    }

    let secret = decode_base32(trimmed)?;
    Ok(ParsedTotpSpec {
        secret,
        digits: 6,
        period: 30,
        algorithm: TotpAlgorithm::Sha1,
    })
}

fn decode_base32(input: &str) -> AppResult<Vec<u8>> {
    let mut buffer: u32 = 0;
    let mut bits_left: u32 = 0;
    let mut output = Vec::with_capacity(input.len() * 5 / 8);

    for ch in input.chars() {
        if ch.is_whitespace() || ch == '-' || ch == '=' {
            continue;
        }
        let val = match ch.to_ascii_uppercase() {
            'A'..='Z' => (ch.to_ascii_uppercase() as u32) - ('A' as u32),
            '2'..='7' => (ch as u32) - ('2' as u32) + 26,
            _ => {
                return Err(AppError::InvalidInput(
                    "2FA 秘钥包含无效的 Base32 字符".to_owned(),
                ));
            }
        };
        buffer = (buffer << 5) | val;
        bits_left += 5;
        if bits_left >= 8 {
            bits_left -= 8;
            output.push(((buffer >> bits_left) & 0xff) as u8);
        }
    }

    if output.is_empty() {
        return Err(AppError::InvalidInput("2FA 秘钥长度不足".to_owned()));
    }
    Ok(output)
}

fn generate_hotp(
    secret: &[u8],
    counter: u64,
    digits: u32,
    algorithm: TotpAlgorithm,
) -> AppResult<String> {
    let msg = counter.to_be_bytes();
    let digest: Vec<u8> = match algorithm {
        TotpAlgorithm::Sha1 => {
            let mut mac = <Hmac<Sha1>>::new_from_slice(secret)
                .map_err(|_| AppError::InvalidInput("HMAC-SHA1 密钥无效".to_owned()))?;
            mac.update(&msg);
            mac.finalize().into_bytes().to_vec()
        }
        TotpAlgorithm::Sha256 => {
            let mut mac = <Hmac<Sha256>>::new_from_slice(secret)
                .map_err(|_| AppError::InvalidInput("HMAC-SHA256 密钥无效".to_owned()))?;
            mac.update(&msg);
            mac.finalize().into_bytes().to_vec()
        }
        TotpAlgorithm::Sha512 => {
            let mut mac = <Hmac<Sha512>>::new_from_slice(secret)
                .map_err(|_| AppError::InvalidInput("HMAC-SHA512 密钥无效".to_owned()))?;
            mac.update(&msg);
            mac.finalize().into_bytes().to_vec()
        }
    };

    let offset = (digest[digest.len() - 1] & 0x0f) as usize;
    if offset + 4 > digest.len() {
        return Err(AppError::InvalidInput("HMAC 摘要长度异常".to_owned()));
    }
    let binary = (u32::from(digest[offset] & 0x7f) << 24)
        | (u32::from(digest[offset + 1]) << 16)
        | (u32::from(digest[offset + 2]) << 8)
        | u32::from(digest[offset + 3]);

    let modulo = 10u32.pow(digits);
    Ok(format!("{:0width$}", binary % modulo, width = digits as usize))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compute_totp_should_match_rfc6238_sha1_vector() {
        // RFC 6238 test secret "12345678901234567890" in Base32 is GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ
        let uri = "otpauth://totp/Test:alice?secret=GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ&digits=8&period=30";
        let res = compute_totp_at(uri, 59).unwrap();
        assert_eq!(res.code, "94287082");
        assert_eq!(res.remaining_seconds, 1);
    }

    #[test]
    fn compute_totp_should_accept_raw_base32_with_spaces() {
        let res = compute_totp_at("JBSW Y3DP EHPK 3PXP", 1_700_000_000).unwrap();
        assert_eq!(res.code.len(), 6);
        assert_eq!(res.period, 30);
    }

    #[test]
    fn compute_totp_should_reject_invalid_base32() {
        let err = compute_totp_at("INVALID!1890", 59).unwrap_err();
        assert!(matches!(err, AppError::InvalidInput(_)));
    }
}
