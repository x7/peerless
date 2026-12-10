use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Default)]
pub struct Rate {
    pub total: u64,
    seen: u64,
    value: f64,
}

impl Rate {
    pub fn add(&mut self, n: u64) {
        self.total += n;
    }

    pub fn tick(&mut self, secs: f64) {
        let fresh = (self.total - self.seen) as f64 / secs.max(0.001);
        self.seen = self.total;
        self.value = self.value * 0.6 + fresh * 0.4;
        if fresh == 0.0 && self.value < 2048.0 {
            self.value = 0.0;
        }
    }

    pub fn get(&self) -> u64 {
        self.value as u64
    }

    pub fn idle(&mut self) {
        self.seen = self.total;
        self.value = 0.0;
    }
}

pub struct Limiter {
    rate: AtomicU64,
    bucket: Mutex<(f64, Instant)>,
}

impl Default for Limiter {
    fn default() -> Self {
        Limiter { rate: AtomicU64::new(0), bucket: Mutex::new((0.0, Instant::now())) }
    }
}

impl Limiter {
    pub fn set(&self, bytes_per_sec: u64) {
        self.rate.store(bytes_per_sec, Ordering::Relaxed);
    }

    pub fn limit(&self) -> u64 {
        self.rate.load(Ordering::Relaxed)
    }

    fn wait_for(&self, n: usize) -> Option<Duration> {
        let rate = self.limit() as f64;
        if rate == 0.0 {
            return None;
        }

        let mut b = self.bucket.lock().unwrap();
        let now = Instant::now();
        b.0 = (b.0 + now.duration_since(b.1).as_secs_f64() * rate).min(rate);
        b.1 = now;
        if b.0 >= n as f64 || b.0 >= rate {
            b.0 -= n as f64;
            return None;
        }

        Some(Duration::from_secs_f64((n as f64 - b.0) / rate))
    }

    pub async fn take(&self, n: usize) {
        while let Some(wait) = self.wait_for(n) {
            tokio::time::sleep(wait).await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rate_smooths() {
        let mut r = Rate::default();
        r.add(1000);
        r.tick(1.0);
        assert_eq!(r.get(), 400);
        r.add(1000);
        r.tick(1.0);
        assert_eq!(r.get(), 640);
        r.tick(1.0);
        assert_eq!(r.get(), 0);
    }

    #[tokio::test]
    async fn limiter_paces() {
        let l = Limiter::default();
        l.set(100_000);
        let start = Instant::now();
        for _ in 0..30 {
            l.take(10_000).await;
        }

        let took = start.elapsed().as_secs_f64();
        assert!(took > 1.5 && took < 3.5, "took {took}");
    }
}
