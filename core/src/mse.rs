use std::io;
use std::pin::Pin;
use std::sync::LazyLock;
use std::task::{Context, Poll};

use anyhow::{Result, anyhow, bail};
use num_bigint::BigUint;
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt, BufWriter, ReadBuf};
use tokio::net::TcpStream;
use tokio::net::tcp::{OwnedReadHalf, OwnedWriteHalf};

use crate::metainfo::{Hash, sha1};
use crate::wire::Handshake;

const PLAIN: u32 = 1;
const RC4: u32 = 2;
const MAX_PAD: usize = 512;
const PRIME: &[u8] = b"FFFFFFFFFFFFFFFFC90FDAA22168C234C4C6628B80DC1CD129024E088A67CC74020BBEA63B139B22514A08798E3404DDEF9519B3CD3A431B302B0A6DF25F14374FE1356D6D51C245E485B576625E7EC6F44C42E9A63A36210000000000090563";

static P: LazyLock<BigUint> = LazyLock::new(|| BigUint::parse_bytes(PRIME, 16).expect("valid prime"));

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Encryption {
    #[default]
    Prefer,
    Require,
    Off,
}

#[derive(Clone)]
pub struct Rc4 {
    s: [u8; 256],
    i: u8,
    j: u8,
}

impl Rc4 {
    pub fn new(key: &[u8]) -> Rc4 {
        let mut s: [u8; 256] = std::array::from_fn(|i| i as u8);
        let mut j = 0u8;
        for i in 0..256 {
            j = j.wrapping_add(s[i]).wrapping_add(key[i % key.len()]);
            s.swap(i, j as usize);
        }

        Rc4 { s, i: 0, j: 0 }
    }

    fn keyed(key: &[u8]) -> Rc4 {
        let mut r = Rc4::new(key);
        r.apply(&mut [0u8; 1024]);

        r
    }

    pub fn apply(&mut self, data: &mut [u8]) {
        for b in data {
            self.i = self.i.wrapping_add(1);
            self.j = self.j.wrapping_add(self.s[self.i as usize]);
            self.s.swap(self.i as usize, self.j as usize);
            let idx = self.s[self.i as usize].wrapping_add(self.s[self.j as usize]);
            *b ^= self.s[idx as usize];
        }
    }
}

fn crypt(c: &mut Option<Rc4>, data: &mut [u8]) {
    if let Some(c) = c {
        c.apply(data);
    }
}

struct Dh {
    private: BigUint,
    public: [u8; 96],
}

fn pad96(n: &BigUint) -> [u8; 96] {
    let b = n.to_bytes_be();
    let mut out = [0u8; 96];
    out[96 - b.len()..].copy_from_slice(&b);

    out
}

impl Dh {
    fn new() -> Dh {
        let private = BigUint::from_bytes_be(&rand::random::<[u8; 20]>());
        let public = pad96(&BigUint::from(2u8).modpow(&private, &P));

        Dh { private, public }
    }

    fn secret(&self, other: &[u8]) -> Result<[u8; 96]> {
        let y = BigUint::from_bytes_be(other);
        if y <= BigUint::from(1u8) || y >= *P {
            bail!("bad key from peer");
        }

        Ok(pad96(&y.modpow(&self.private, &P)))
    }
}

fn hash(parts: &[&[u8]]) -> Hash {
    sha1(&parts.concat())
}

fn xor(a: &Hash, b: &Hash) -> Vec<u8> {
    a.iter().zip(b).map(|(x, y)| x ^ y).collect()
}

fn padding() -> Vec<u8> {
    let len = rand::random_range(0..=MAX_PAD);

    (0..len).map(|_| rand::random::<u8>()).collect()
}

fn be16(b: &[u8]) -> usize {
    u16::from_be_bytes([b[0], b[1]]) as usize
}

fn be32(b: &[u8]) -> u32 {
    u32::from_be_bytes([b[0], b[1], b[2], b[3]])
}

fn pick(provide: u32, policy: Encryption) -> Result<u32> {
    if provide & RC4 != 0 {
        return Ok(RC4);
    }

    if provide & PLAIN != 0 && policy != Encryption::Require {
        return Ok(PLAIN);
    }

    bail!("no encryption mode in common")
}

pub struct Link {
    stream: TcpStream,
    raw: Vec<u8>,
    plain: Vec<u8>,
    dec: Option<Rc4>,
    enc: Option<Rc4>,
}

impl Link {
    pub fn new(stream: TcpStream) -> Link {
        Link { stream, raw: Vec::new(), plain: Vec::new(), dec: None, enc: None }
    }

    pub fn encrypted(&self) -> bool {
        self.enc.is_some()
    }

    async fn fill(&mut self, n: usize) -> Result<()> {
        let mut buf = [0u8; 4096];
        while self.raw.len() < n {
            let got = self.stream.read(&mut buf).await?;
            if got == 0 {
                bail!("connection closed");
            }

            self.raw.extend_from_slice(&buf[..got]);
        }

        Ok(())
    }

    pub async fn recv(&mut self, n: usize) -> Result<Vec<u8>> {
        let early = n.min(self.plain.len());
        let mut out: Vec<u8> = self.plain.drain(..early).collect();
        let rest = n - early;
        self.fill(rest).await?;
        let mut tail: Vec<u8> = self.raw.drain(..rest).collect();
        crypt(&mut self.dec, &mut tail);
        out.extend(tail);

        Ok(out)
    }

    pub async fn send(&mut self, data: &[u8]) -> Result<()> {
        let mut buf = data.to_vec();
        crypt(&mut self.enc, &mut buf);
        self.stream.write_all(&buf).await?;

        Ok(())
    }

    async fn scan(&mut self, marker: &[u8]) -> Result<()> {
        loop {
            if let Some(i) = self.raw.windows(marker.len()).position(|w| w == marker) {
                self.raw.drain(..i);
                return Ok(());
            }

            if self.raw.len() >= MAX_PAD + marker.len() {
                bail!("encryption handshake out of sync");
            }

            let want = self.raw.len() + 1;
            self.fill(want).await?;
        }
    }

    pub async fn plain_handshake(&mut self) -> Result<bool> {
        self.fill(20).await?;

        Ok(self.raw[0] == 19 && &self.raw[1..20] == b"BitTorrent protocol")
    }

    pub async fn read_handshake(&mut self) -> Result<Handshake> {
        let buf: [u8; 68] = self.recv(68).await?.try_into().map_err(|_| anyhow!("short handshake"))?;

        Handshake::parse(&buf)
    }

    fn settle(&mut self, select: u32, allowed: u32) -> Result<()> {
        if select.count_ones() != 1 || select & allowed == 0 {
            bail!("peer picked an encryption mode we did not offer");
        }

        if select == PLAIN {
            self.enc = None;
            self.dec = None;
        }

        Ok(())
    }

    async fn skip_pad(&mut self) -> Result<()> {
        let len = be16(&self.recv(2).await?);
        if len > MAX_PAD {
            bail!("padding too long");
        }

        self.recv(len).await?;

        Ok(())
    }

    pub async fn initiate(&mut self, skey: &Hash) -> Result<()> {
        let dh = Dh::new();
        self.send(&[&dh.public[..], &padding()].concat()).await?;
        let yb = self.recv(96).await?;
        let s = dh.secret(&yb)?;
        let mixed = xor(&hash(&[b"req2", skey]), &hash(&[b"req3", &s]));
        self.send(&[&hash(&[b"req1", &s])[..], &mixed].concat()).await?;

        self.enc = Some(Rc4::keyed(&hash(&[b"keyA", &s, skey])));
        let dec = Rc4::keyed(&hash(&[b"keyB", &s, skey]));
        let mut msg = vec![0u8; 8];
        msg.extend(RC4.to_be_bytes());
        msg.extend([0u8; 4]);
        self.send(&msg).await?;

        let mut vc = [0u8; 8];
        dec.clone().apply(&mut vc);
        self.scan(&vc).await?;
        self.dec = Some(dec);
        self.recv(8).await?;
        let select = be32(&self.recv(4).await?);
        self.skip_pad().await?;

        self.settle(select, RC4)
    }

    pub async fn respond(&mut self, hashes: &[Hash], policy: Encryption) -> Result<Hash> {
        let ya = self.recv(96).await?;
        let dh = Dh::new();
        self.send(&[&dh.public[..], &padding()].concat()).await?;
        let s = dh.secret(&ya)?;
        self.scan(&hash(&[b"req1", &s])).await?;
        self.recv(20).await?;
        let mixed = self.recv(20).await?;
        let req3 = hash(&[b"req3", &s]);
        let skey = *hashes.iter().find(|h| xor(&hash(&[b"req2", &h[..]]), &req3) == mixed).ok_or_else(|| anyhow!("peer asked for a torrent we don't have"))?;

        self.dec = Some(Rc4::keyed(&hash(&[b"keyA", &s, &skey])));
        self.enc = Some(Rc4::keyed(&hash(&[b"keyB", &s, &skey])));
        if self.recv(8).await? != [0u8; 8] {
            bail!("bad verification constant");
        }

        let provide = be32(&self.recv(4).await?);
        self.skip_pad().await?;
        let ia_len = be16(&self.recv(2).await?);
        let ia = self.recv(ia_len).await?;
        let select = pick(provide, policy)?;
        let mut msg = vec![0u8; 8];
        msg.extend(select.to_be_bytes());
        msg.extend([0u8; 2]);
        self.send(&msg).await?;
        self.settle(select, select)?;
        self.plain = ia;

        Ok(skey)
    }

    pub fn split(mut self) -> (Reader, Writer) {
        let mut rest = std::mem::take(&mut self.raw);
        crypt(&mut self.dec, &mut rest);
        self.plain.extend(rest);
        let (rd, wr) = self.stream.into_split();

        (Reader { inner: rd, pre: self.plain, pos: 0, dec: self.dec }, Writer { inner: BufWriter::with_capacity(64 * 1024, wr), enc: self.enc })
    }
}

pub struct Reader {
    inner: OwnedReadHalf,
    pre: Vec<u8>,
    pos: usize,
    dec: Option<Rc4>,
}

impl AsyncRead for Reader {
    fn poll_read(self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &mut ReadBuf<'_>) -> Poll<io::Result<()>> {
        let me = self.get_mut();
        if me.pos < me.pre.len() {
            let n = (me.pre.len() - me.pos).min(buf.remaining());
            buf.put_slice(&me.pre[me.pos..me.pos + n]);
            me.pos += n;

            return Poll::Ready(Ok(()));
        }

        let start = buf.filled().len();
        let res = Pin::new(&mut me.inner).poll_read(cx, buf);
        crypt(&mut me.dec, &mut buf.filled_mut()[start..]);

        res
    }
}

pub struct Writer {
    inner: BufWriter<OwnedWriteHalf>,
    enc: Option<Rc4>,
}

impl Writer {
    pub async fn send(&mut self, mut bytes: Vec<u8>) -> Result<()> {
        crypt(&mut self.enc, &mut bytes);
        self.inner.write_all(&bytes).await?;

        Ok(())
    }

    pub async fn flush(&mut self) -> Result<()> {
        self.inner.flush().await?;

        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::net::TcpListener;

    #[test]
    fn rc4_known_vector() {
        let mut data = *b"Plaintext";
        Rc4::new(b"Key").apply(&mut data);
        assert_eq!(crate::metainfo::hex(&data), "bbf316e8d940af0ad3");
    }

    #[test]
    fn prime_is_768_bits() {
        assert_eq!(P.bits(), 768);
    }

    async fn pair() -> (Link, Link) {
        let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = l.local_addr().unwrap();
        let (a, b) = tokio::join!(TcpStream::connect(addr), l.accept());

        (Link::new(a.unwrap()), Link::new(b.unwrap().0))
    }

    async fn shake(inc: Encryption) -> (Result<()>, Result<Hash>, Link, Link) {
        let (mut a, mut b) = pair().await;
        let skey = [7u8; 20];
        let hashes = [[1u8; 20], skey];
        let (ra, rb) = tokio::join!(a.initiate(&skey), b.respond(&hashes, inc));

        (ra, rb, a, b)
    }

    async fn talk(mut a: Link, mut b: Link) {
        a.send(b"hello from a, a bit longer than one block").await.unwrap();
        assert_eq!(b.recv(41).await.unwrap(), b"hello from a, a bit longer than one block");
        b.send(b"and back").await.unwrap();
        let (mut rd, _w) = a.split();
        let mut got = [0u8; 8];
        rd.read_exact(&mut got).await.unwrap();
        assert_eq!(&got, b"and back");
    }

    #[tokio::test]
    async fn rc4_both_ways() {
        let (ra, rb, a, b) = shake(Encryption::Prefer).await;
        ra.unwrap();
        assert_eq!(rb.unwrap(), [7u8; 20]);
        assert!(a.encrypted() && b.encrypted());
        talk(a, b).await;
    }

    #[tokio::test]
    async fn required_on_both_sides() {
        let (ra, rb, a, b) = shake(Encryption::Require).await;
        ra.unwrap();
        rb.unwrap();
        talk(a, b).await;
    }

    #[tokio::test]
    async fn unknown_torrent_is_refused() {
        let (mut a, mut b) = pair().await;
        let (ra, rb) = tokio::join!(
            tokio::time::timeout(std::time::Duration::from_secs(2), a.initiate(&[9u8; 20])),
            async {
                let r = b.respond(&[[1u8; 20]], Encryption::Prefer).await;
                drop(b);

                r
            }
        );
        assert!(rb.is_err());
        assert!(!matches!(ra, Ok(Ok(()))));
    }

    #[tokio::test]
    async fn plain_handshake_is_spotted() {
        let (mut a, mut b) = pair().await;
        a.send(&Handshake { info_hash: [3; 20], peer_id: [4; 20], extensions: true, dht: false }.to_bytes()).await.unwrap();
        assert!(b.plain_handshake().await.unwrap());
        assert_eq!(b.read_handshake().await.unwrap().info_hash, [3; 20]);
    }

    #[tokio::test]
    async fn leftover_bytes_survive_split() {
        let (ra, rb, mut a, mut b) = shake(Encryption::Prefer).await;
        ra.unwrap();
        rb.unwrap();
        a.send(b"one").await.unwrap();
        a.send(b"two").await.unwrap();
        assert_eq!(b.recv(1).await.unwrap(), b"o");
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        let (mut rd, _w) = b.split();
        let mut rest = [0u8; 5];
        rd.read_exact(&mut rest).await.unwrap();
        assert_eq!(&rest, b"netwo");
    }
}
