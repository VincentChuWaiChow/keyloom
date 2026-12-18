//! Stable key encoding and deterministic write sharding. No provider dependencies.
use crate::{Error, Result};
use sha2::{Digest, Sha256};

pub(crate) fn component(s: &str) -> Result<()> {
    if !(1..=128).contains(&s.len())
        || !s
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
    {
        return Err(Error::InvalidKey);
    }
    Ok(())
}

/// Join validated label/value pairs. Reject reserved delimiters instead of silently escaping them.
pub fn composite(parts: &[(&str, &str)]) -> Result<String> {
    if parts.is_empty() {
        return Err(Error::InvalidKey);
    }
    let mut out = String::new();
    for &(name, value) in parts {
        component(name)?;
        component(value)?;
        if !out.is_empty() {
            out.push('#')
        }
        out.push_str(name);
        out.push('#');
        out.push_str(value);
    }
    if out.len() > 1024 {
        return Err(Error::InvalidKey);
    }
    Ok(out)
}

/// Schema setting, fixed for the lifetime of an index. The read budget caps fan-out at 64.
#[derive(Debug, Clone, Copy)]
pub struct Shards(u8);
impl Shards {
    pub fn new(count: u8) -> Result<Self> {
        if !(1..=64).contains(&count) {
            return Err(Error::InvalidKey);
        }
        Ok(Self(count))
    }
    pub fn count(self) -> u8 {
        self.0
    }
    /// SHA-256 over the immutable id. First four bytes, big endian, modulo count.
    pub fn bucket(self, id: &str) -> Result<u8> {
        component(id)?;
        let digest = Sha256::digest(id.as_bytes());
        let n = u32::from_be_bytes([digest[0], digest[1], digest[2], digest[3]]);
        Ok((n % u32::from(self.0)) as u8)
    }
    fn suffix(self, base: &str, b: u8) -> String {
        if self.0 == 1 {
            base.to_owned()
        } else {
            format!("{base}#SHARD#{b:02}")
        }
    }
    pub fn partition(self, base: &str, b: u8) -> Result<String> {
        if b >= self.0 || base.is_empty() || base.len() > 1024 {
            return Err(Error::InvalidKey);
        }
        Ok(self.suffix(base, b))
    }
    pub fn for_write(self, base: &str, id: &str) -> Result<String> {
        self.partition(base, self.bucket(id)?)
    }
    pub fn for_read(self, base: &str) -> Result<Vec<String>> {
        (0..self.0).map(|i| self.partition(base, i)).collect()
    }
}
