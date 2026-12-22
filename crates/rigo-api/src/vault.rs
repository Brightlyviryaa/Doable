//! Encrypts the secrets of workspaces, in the two formats of the original:
//! `pgp_sym`, done by Postgres with one key, and `envelope_v1`, where each
//! workspace has its own key, itself encrypted with `DOABLE_KEK`.
//!
//! `envelope_v1` is, in base64: a version (1 byte), the number of the
//! workspace's key (4), a nonce (12), a tag (16), and the encrypted text.

use aws_lc_rs::aead::{AES_256_GCM, Aad, LessSafeKey, Nonce, RandomizedNonceKey, UnboundKey};
use base64::{Engine, engine::general_purpose::STANDARD};
use rigo_common::db::Error;
use serde_json::Value;

use crate::{db::Db, params};

const VERSION: u8 = 1;
/// Of what belongs to no workspace, and is encrypted with `DOABLE_KEK` itself:
/// this, a nonce, a tag and the encrypted text.
const SEALED: u8 = 0x10;
const NONCE: usize = 12;
const TAG: usize = 16;
const HEADER: usize = 5 + NONCE + TAG;

type Key = [u8; 32];

pub struct Vault {
    /// What Postgres encrypts with.
    pub passphrase: String,
    kek: Option<Key>,
    /// Whether to write `envelope_v1`. Both formats can always be read.
    pub envelope: bool,
}

struct Sealed {
    nonce: Vec<u8>,
    tag: Vec<u8>,
    text: Vec<u8>,
}

fn seal(key: &Key, text: &[u8]) -> Result<Sealed, Error> {
    let mut text = text.to_vec();
    let key = RandomizedNonceKey::new(&AES_256_GCM, key).map_err(|_| "cannot use the key")?;
    let sealed = key.seal_in_place_separate_tag(Aad::empty(), &mut text);
    let (nonce, tag) = sealed.map_err(|_| "cannot encrypt")?;
    Ok(Sealed { nonce: nonce.as_ref().to_vec(), tag: tag.as_ref().to_vec(), text })
}

fn open(key: &Key, nonce: &[u8], tag: &[u8], text: &[u8]) -> Result<Vec<u8>, Error> {
    const WRONG: &str = "cannot decrypt: another key, or changed data";
    let key = LessSafeKey::new(UnboundKey::new(&AES_256_GCM, key).map_err(|_| "cannot use the key")?);
    let nonce = Nonce::try_assume_unique_for_key(nonce).map_err(|_| WRONG)?;
    let mut text = text.to_vec();
    text.extend_from_slice(tag);
    Ok(key.open_in_place(nonce, Aad::empty(), &mut text).map_err(|_| WRONG)?.to_vec())
}

impl Vault {
    /// `kek` is in base64.
    pub fn new(passphrase: String, kek: Option<&str>, envelope: bool) -> Result<Self, Error> {
        let kek = match kek {
            Some(kek) => {
                let bytes = STANDARD.decode(kek.trim()).map_err(|error| format!("DOABLE_KEK: {error}"))?;
                Some(bytes.try_into().map_err(|_| "DOABLE_KEK must be 32 bytes in base64")?)
            }
            None => None,
        };
        Ok(Self { passphrase, kek, envelope })
    }

    fn kek(&self) -> Result<&Key, Error> {
        self.kek.as_ref().ok_or_else(|| "DOABLE_KEK is not set".into())
    }

    /// The key of a workspace. They are not kept in memory, so one that was
    /// replaced is never used again.
    async fn key(&self, db: &Db, workspace: &str, number: Option<u32>) -> Result<Option<(u32, Key)>, Error> {
        const QUERY: &str = "
            SELECT key_version, encode(wrapped_dek, 'hex') AS text, encode(wrapped_iv, 'hex') AS nonce,
              encode(wrapped_tag, 'hex') AS tag
            FROM workspace_keys
            WHERE workspace_id = $1 AND CASE WHEN $2::int4 IS NULL THEN active ELSE key_version = $2 END
            ORDER BY key_version DESC LIMIT 1";
        let number = number.map(i64::from);
        let Some(row) = db.one(QUERY, params![workspace, number]).await? else { return Ok(None) };
        let bytes = |name: &str| hex::decode(row[name].as_str().unwrap_or_default());
        let key = open(self.kek()?, &bytes("nonce")?, &bytes("tag")?, &bytes("text")?)?;
        let number = row["key_version"].as_u64().unwrap_or_default().try_into()?;
        Ok(Some((number, key.try_into().map_err(|_| "a workspace key has the wrong length")?)))
    }

    async fn new_key(&self, db: &Db, workspace: &str) -> Result<(u32, Key), Error> {
        let mut key = [0; 32];
        getrandom::fill(&mut key).map_err(|error| error.to_string())?;
        let sealed = seal(self.kek()?, &key)?;
        // If another request was first, its key is the one to use.
        const QUERY: &str = "
            INSERT INTO workspace_keys (workspace_id, key_version, wrapped_dek, wrapped_iv, wrapped_tag, active)
            VALUES ($1, 1, decode($2, 'hex'), decode($3, 'hex'), decode($4, 'hex'), true)
            ON CONFLICT (workspace_id, key_version) DO NOTHING";
        let [text, nonce, tag] = [sealed.text, sealed.nonce, sealed.tag].map(hex::encode);
        db.all(QUERY, params![workspace, text, nonce, tag]).await?;
        self.key(db, workspace, None).await?.ok_or_else(|| "the workspace has no active key".into())
    }

    pub async fn encrypt(&self, db: &Db, workspace: &str, text: &str) -> Result<String, Error> {
        let (number, key) = match self.key(db, workspace, None).await? {
            Some(key) => key,
            None => self.new_key(db, workspace).await?,
        };
        let sealed = seal(&key, text.as_bytes())?;
        let blob = [&[VERSION], &number.to_be_bytes()[..], &sealed.nonce, &sealed.tag, &sealed.text].concat();
        Ok(STANDARD.encode(blob))
    }

    pub async fn decrypt(&self, db: &Db, workspace: &str, blob: &str) -> Result<String, Error> {
        // Postgres breaks base64 into lines.
        let blob: String = blob.split_whitespace().collect();
        let blob = STANDARD.decode(blob)?;
        if blob.len() < HEADER || blob[0] != VERSION {
            return Err("not in the envelope_v1 format".into());
        }
        let number = u32::from_be_bytes([blob[1], blob[2], blob[3], blob[4]]);
        let key = self.key(db, workspace, Some(number)).await?;
        let (_, key) = key.ok_or_else(|| format!("the workspace has no key number {number}"))?;
        let text = open(&key, &blob[5..5 + NONCE], &blob[5 + NONCE..HEADER], &blob[HEADER..])?;
        Ok(String::from_utf8_lossy(&text).into_owned())
    }

    pub fn seal(&self, text: &str) -> Result<String, Error> {
        let sealed = seal(self.kek()?, text.as_bytes())?;
        Ok(STANDARD.encode([&[SEALED], &sealed.nonce[..], &sealed.tag, &sealed.text].concat()))
    }

    pub fn unseal(&self, blob: &str) -> Result<String, Error> {
        let blob = STANDARD.decode(blob)?;
        if blob.len() < 1 + NONCE + TAG || blob[0] != SEALED {
            return Err("not encrypted with DOABLE_KEK".into());
        }
        let (nonce, rest) = blob[1..].split_at(NONCE);
        let (tag, text) = rest.split_at(TAG);
        Ok(String::from_utf8(open(self.kek()?, nonce, tag, text)?)?)
    }

    /// Reads a row of which the query selected `envelope`, in base64, or
    /// `plain`, which Postgres decrypted.
    pub async fn read(&self, db: &Db, workspace: &str, row: &Value) -> Result<Option<String>, Error> {
        match row["envelope"].as_str() {
            Some(blob) => self.decrypt(db, workspace, blob).await.map(Some),
            None => Ok(row["plain"].as_str().map(str::to_owned)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_was_changed_or_has_another_key_is_refused() {
        let sealed = seal(&[1; 32], b"text").unwrap();
        assert_ne!(sealed.nonce, seal(&[1; 32], b"text").unwrap().nonce);
        assert_eq!(open(&[1; 32], &sealed.nonce, &sealed.tag, &sealed.text).unwrap(), b"text");
        assert!(open(&[2; 32], &sealed.nonce, &sealed.tag, &sealed.text).is_err());
        assert!(open(&[1; 32], &sealed.nonce, &sealed.tag, b"tex.").is_err());
        assert!(open(&[1; 32], b"short", &sealed.tag, &sealed.text).is_err());
    }

    #[test]
    fn what_was_sealed_comes_back() {
        let vault = Vault::new(String::new(), Some("MDEyMzQ1Njc4OWFiY2RlZjAxMjM0NTY3ODlhYmNkZWY="), true).unwrap();
        // The second one is from the original.
        let old = "EDJBWHfhg+7Fq2r1QQdRQ0WeDHOYSl+Zk9/5yfXp6BSaSFfy5057nQVEGpz8DUkQaIIMQYUaWsMceUIEmw==";
        for blob in [vault.seal("JBSWY3DPEHPK3PXPJBSWY3DPEHPK3PXP").unwrap().as_str(), old] {
            assert_eq!(vault.unseal(blob).unwrap(), "JBSWY3DPEHPK3PXPJBSWY3DPEHPK3PXP");
        }
        assert!(vault.unseal("EDJB").is_err() && vault.unseal("x").is_err());
    }

    #[test]
    fn keys_must_have_32_bytes() {
        assert!(Vault::new(String::new(), Some("c2hvcnQ="), true).is_err());
        assert!(Vault::new(String::new(), Some("not base64"), true).is_err());
        assert!(Vault::new(String::new(), None, true).unwrap().kek().is_err());
    }
}
