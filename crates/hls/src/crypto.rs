//! AES-128-CBC decryption with PKCS#7 padding, as used by `EXT-X-KEY:METHOD=AES-128`.

use aes::cipher::{BlockDecryptMut, KeyIvInit, block_padding::Pkcs7};
use sluice_core::{Error, ErrorKind, Result};

type Aes128CbcDec = cbc::Decryptor<aes::Aes128>;

/// Decrypts one piece. Errors never mention the key or the plaintext.
pub fn decrypt_aes128_cbc(cipher: &[u8], key: &[u8; 16], iv: &[u8; 16]) -> Result<Vec<u8>> {
    if cipher.is_empty() || !cipher.len().is_multiple_of(16) {
        return Err(Error::new(
            ErrorKind::InvalidInput,
            "无法解密片段：密文长度不是 16 字节的整数倍",
        ));
    }
    let mut buf = cipher.to_vec();
    let plain = Aes128CbcDec::new(&(*key).into(), &(*iv).into())
        .decrypt_padded_mut::<Pkcs7>(&mut buf)
        .map_err(|_| Error::new(ErrorKind::InvalidInput, "无法解密片段：密钥或数据不正确"))?;
    Ok(plain.to_vec())
}

#[cfg(test)]
mod tests {
    use aes::cipher::{BlockEncryptMut, block_padding::Pkcs7 as EncPkcs7};
    use cbc::Encryptor;

    use super::*;

    type Aes128CbcEnc = Encryptor<aes::Aes128>;

    fn encrypt(plain: &[u8], key: &[u8; 16], iv: &[u8; 16]) -> Vec<u8> {
        let mut buf = vec![0u8; plain.len() + 16];
        buf[..plain.len()].copy_from_slice(plain);
        let n = Aes128CbcEnc::new(&(*key).into(), &(*iv).into())
            .encrypt_padded_mut::<EncPkcs7>(&mut buf, plain.len())
            .expect("encrypt")
            .len();
        buf.truncate(n);
        buf
    }

    #[test]
    fn round_trips_known_vectors() {
        // NIST SP 800-38A F.2.1 CBC-AES128: key 2b7e1516..., IV 000102...0f.
        let key = [
            0x2b, 0x7e, 0x15, 0x16, 0x28, 0xae, 0xd2, 0xa6, 0xab, 0xf7, 0x15, 0x88, 0x09, 0xcf,
            0x4f, 0x3c,
        ];
        let iv = [
            0x00, 0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x08, 0x09, 0x0a, 0x0b, 0x0c, 0x0d,
            0x0e, 0x0f,
        ];
        let plain = [
            0x6b, 0xc1, 0xbe, 0xe2, 0x2e, 0x40, 0x9f, 0x96, 0xe9, 0x3d, 0x7e, 0x11, 0x73, 0x93,
            0x17, 0x2a,
        ];
        let cipher = [
            0x76, 0x49, 0xab, 0xac, 0x81, 0x19, 0xb2, 0x46, 0xce, 0xe9, 0x8e, 0x9b, 0x12, 0xe9,
            0x19, 0x7d,
        ];
        let enc = encrypt(&plain, &key, &iv);
        assert_eq!(&enc[..16], &cipher);
        let dec = decrypt_aes128_cbc(&enc, &key, &iv).expect("decrypt");
        assert_eq!(dec, plain);
    }

    #[test]
    fn rejects_bad_length_and_bad_padding() {
        let key = [0x11; 16];
        let iv = [0x22; 16];
        assert!(decrypt_aes128_cbc(&[], &key, &iv).is_err());
        assert!(decrypt_aes128_cbc(&[0u8; 15], &key, &iv).is_err());
        // Random bytes decrypt to garbage padding almost surely.
        let err = decrypt_aes128_cbc(&[0xffu8; 16], &key, &iv).unwrap_err();
        assert_eq!(err.kind, ErrorKind::InvalidInput);
        assert!(!err.message.contains("11"));
    }
}
