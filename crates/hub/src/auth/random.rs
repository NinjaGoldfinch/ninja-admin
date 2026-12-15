//! Randomness is an input, so tests need none.

use ring::rand::{SecureRandom, SystemRandom as RingRandom};

/// The source failed. A caller answers 503: it never falls back to a weaker id.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RandomError;

pub trait Random: Send + Sync + 'static {
    fn fill(&self, buf: &mut [u8]) -> Result<(), RandomError>;
}

/// The operating system's source, through ring.
pub struct SystemRandom(RingRandom);

impl SystemRandom {
    pub fn new() -> SystemRandom {
        SystemRandom(RingRandom::new())
    }
}

impl Default for SystemRandom {
    fn default() -> Self {
        SystemRandom::new()
    }
}

impl Random for SystemRandom {
    fn fill(&self, buf: &mut [u8]) -> Result<(), RandomError> {
        self.0.fill(buf).map_err(|_| RandomError)
    }
}

pub fn bytes<const N: usize>(random: &dyn Random) -> Result<[u8; N], RandomError> {
    let mut out = [0u8; N];
    random.fill(&mut out)?;
    Ok(out)
}
