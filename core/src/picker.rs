use std::collections::{HashMap, HashSet};

use crate::wire::BLOCK;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Bitfield {
    bits: Vec<u8>,
    len: usize,
}

impl Bitfield {
    pub fn new(len: usize) -> Bitfield {
        Bitfield { bits: vec![0; len.div_ceil(8)], len }
    }

    pub fn full(len: usize) -> Bitfield {
        let mut b = Bitfield::new(len);
        (0..len).for_each(|i| b.set(i, true));

        b
    }

    pub fn from_bytes(bytes: &[u8], len: usize) -> Option<Bitfield> {
        if bytes.len() != len.div_ceil(8) {
            return None;
        }

        let mut b = Bitfield { bits: bytes.to_vec(), len };
        (len..b.bits.len() * 8).for_each(|i| b.set_raw(i, false));

        Some(b)
    }

    fn set_raw(&mut self, i: usize, on: bool) {
        let mask = 0x80 >> (i % 8);
        if on {
            self.bits[i / 8] |= mask;
            return;
        }

        self.bits[i / 8] &= !mask;
    }

    pub fn set(&mut self, i: usize, on: bool) {
        if i < self.len {
            self.set_raw(i, on);
        }
    }

    pub fn get(&self, i: usize) -> bool {
        i < self.len && self.bits[i / 8] & (0x80 >> (i % 8)) != 0
    }

    pub fn len(&self) -> usize {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    pub fn count(&self) -> usize {
        self.bits.iter().map(|b| b.count_ones() as usize).sum()
    }

    pub fn all(&self) -> bool {
        self.count() == self.len
    }

    pub fn bytes(&self) -> &[u8] {
        &self.bits
    }

    pub fn ones(&self) -> impl Iterator<Item = usize> + '_ {
        (0..self.len).filter(|&i| self.get(i))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Block {
    pub index: u32,
    pub begin: u32,
    pub length: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Slot {
    Missing,
    Asked(u16),
    Got,
}

#[derive(Debug)]
struct Partial {
    slots: Vec<Slot>,
}

impl Partial {
    fn done(&self) -> bool {
        self.slots.iter().all(|s| *s == Slot::Got)
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum Received {
    Ignored,
    More,
    Complete,
}

#[derive(Debug)]
pub struct Picker {
    piece_length: u64,
    total: u64,
    pub have: Bitfield,
    pub wanted: Bitfield,
    availability: Vec<u32>,
    partial: HashMap<u32, Partial>,
    checking: HashSet<u32>,
}

impl Picker {
    pub fn new(piece_length: u64, total: u64, have: Bitfield) -> Picker {
        let n = have.len();

        Picker { piece_length, total, wanted: Bitfield::full(n), availability: vec![0; n], have, partial: HashMap::new(), checking: HashSet::new() }
    }

    fn piece_size(&self, index: u32) -> u64 {
        (self.total - index as u64 * self.piece_length).min(self.piece_length)
    }

    fn block_count(&self, index: u32) -> usize {
        self.piece_size(index).div_ceil(BLOCK as u64) as usize
    }

    fn block(&self, index: u32, slot: usize) -> Block {
        let begin = slot as u32 * BLOCK;
        let length = (self.piece_size(index) - begin as u64).min(BLOCK as u64) as u32;

        Block { index, begin, length }
    }

    pub fn peer_has(&mut self, index: usize) {
        if let Some(a) = self.availability.get_mut(index) {
            *a += 1;
        }
    }

    pub fn peer_gone(&mut self, bits: &Bitfield) {
        for i in bits.ones() {
            self.availability[i] = self.availability[i].saturating_sub(1);
        }
    }

    pub fn availability(&self, index: usize) -> u32 {
        self.availability[index]
    }

    pub fn needed(&self, index: usize) -> bool {
        self.wanted.get(index) && !self.have.get(index) && !self.checking.contains(&(index as u32))
    }

    pub fn finished(&self) -> bool {
        (0..self.have.len()).all(|i| !self.wanted.get(i) || self.have.get(i))
    }

    pub fn interesting(&self, peer: &Bitfield) -> bool {
        peer.ones().any(|i| self.needed(i))
    }

    fn take_missing(&mut self, index: u32, out: &mut Vec<Block>, max: usize) {
        let slots: Vec<usize> = match self.partial.get(&index) {
            Some(p) => p.slots.iter().enumerate().filter(|(_, s)| **s == Slot::Missing).map(|(i, _)| i).collect(),
            None => return,
        };
        for slot in slots.into_iter().take(max - out.len()) {
            out.push(self.block(index, slot));
            self.partial.get_mut(&index).unwrap().slots[slot] = Slot::Asked(1);
        }
    }

    fn rarest(&self, peer: &Bitfield) -> Option<u32> {
        let mut best: Vec<u32> = Vec::new();
        let mut low = u32::MAX;
        for i in peer.ones() {
            let fresh = self.needed(i) && !self.partial.contains_key(&(i as u32));
            if !fresh || self.availability[i] > low {
                continue;
            }

            if self.availability[i] < low {
                low = self.availability[i];
                best.clear();
            }

            best.push(i as u32);
        }

        match best.len() {
            0 => None,
            n => Some(best[rand::random_range(0..n)]),
        }
    }

    fn endgame(&mut self, peer: &Bitfield, mine: &HashSet<Block>, out: &mut Vec<Block>, max: usize) {
        let mut candidates = Vec::new();
        for (&index, p) in &self.partial {
            if !peer.get(index as usize) || self.checking.contains(&index) {
                continue;
            }

            candidates.extend(p.slots.iter().enumerate().filter(|(_, s)| **s == Slot::Asked(1)).map(|(slot, _)| (index, slot)));
        }

        for (index, slot) in candidates {
            let b = self.block(index, slot);
            if out.len() >= max || mine.contains(&b) || out.contains(&b) {
                continue;
            }

            out.push(b);
            if let Some(Slot::Asked(n)) = self.partial.get_mut(&index).map(|p| &mut p.slots[slot]) {
                *n += 1;
            }
        }
    }

    fn all_asked(&self) -> bool {
        let fresh = (0..self.have.len()).any(|i| self.needed(i) && !self.partial.contains_key(&(i as u32)));
        let missing = self.partial.values().any(|p| p.slots.contains(&Slot::Missing));

        !fresh && !missing
    }

    pub fn pick(&mut self, peer: &Bitfield, max: usize) -> Vec<Block> {
        let mut out = Vec::new();
        let mut started: Vec<u32> = self.partial.keys().copied().filter(|&i| peer.get(i as usize)).collect();
        started.sort_unstable();
        for index in started {
            if out.len() >= max {
                return out;
            }

            self.take_missing(index, &mut out, max);
        }

        while out.len() < max {
            let index = match self.rarest(peer) {
                Some(i) => i,
                None => break,
            };
            let slots = vec![Slot::Missing; self.block_count(index)];
            self.partial.insert(index, Partial { slots });
            self.take_missing(index, &mut out, max);
        }

        out
    }

    pub fn endgame_pick(&mut self, peer: &Bitfield, mine: &HashSet<Block>, max: usize) -> Vec<Block> {
        let mut out = Vec::new();
        if self.all_asked() {
            self.endgame(peer, mine, &mut out, max);
        }

        out
    }

    pub fn release(&mut self, b: &Block) {
        let slot = (b.begin / BLOCK) as usize;
        let s = match self.partial.get_mut(&b.index).and_then(|p| p.slots.get_mut(slot)) {
            Some(s) => s,
            None => return,
        };
        *s = match *s {
            Slot::Asked(n) if n > 1 => Slot::Asked(n - 1),
            Slot::Asked(_) => Slot::Missing,
            other => other,
        };
    }

    pub fn received(&mut self, b: &Block) -> Received {
        let slot = (b.begin / BLOCK) as usize;
        let exact = self.partial.get(&b.index).is_some_and(|p| slot < p.slots.len()) && self.block(b.index, slot) == *b;
        let p = match self.partial.get_mut(&b.index) {
            Some(p) if exact => p,
            _ => return Received::Ignored,
        };
        if p.slots[slot] == Slot::Got {
            return Received::Ignored;
        }

        p.slots[slot] = Slot::Got;
        if !p.done() {
            return Received::More;
        }

        self.checking.insert(b.index);

        Received::Complete
    }

    pub fn lost(&mut self, b: &Block) {
        self.checking.remove(&b.index);
        if let Some(s) = self.partial.get_mut(&b.index).and_then(|p| p.slots.get_mut((b.begin / BLOCK) as usize)) {
            *s = Slot::Missing;
        }
    }

    pub fn verified(&mut self, index: u32, ok: bool) {
        self.checking.remove(&index);
        if ok {
            self.partial.remove(&index);
            self.have.set(index as usize, true);

            return;
        }

        if let Some(p) = self.partial.get_mut(&index) {
            p.slots.iter_mut().for_each(|s| *s = Slot::Missing);
        }
    }

    pub fn in_progress(&self) -> impl Iterator<Item = u32> + '_ {
        self.partial.keys().copied()
    }

    pub fn left(&self) -> u64 {
        (0..self.have.len()).filter(|&i| !self.have.get(i)).map(|i| self.piece_size(i as u32)).sum()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn picker(pieces: usize) -> Picker {
        Picker::new(BLOCK as u64 * 2, BLOCK as u64 * 2 * pieces as u64 - 100, Bitfield::new(pieces))
    }

    #[test]
    fn bitfield_basics() {
        let mut b = Bitfield::new(10);
        b.set(0, true);
        b.set(9, true);
        assert_eq!(b.bytes(), &[0x80, 0x40]);
        assert_eq!(b.count(), 2);
        let c = Bitfield::from_bytes(&[0xff, 0xff], 10).unwrap();
        assert_eq!(c.count(), 10);
        assert!(c.all());
        assert!(Bitfield::from_bytes(&[0xff], 10).is_none());
    }

    #[test]
    fn prefers_rare_and_finishes_started_pieces() {
        let mut p = picker(4);
        let peer = Bitfield::full(4);
        for i in [0, 1, 3] {
            p.peer_has(i);
            p.peer_has(i);
        }

        p.peer_has(2);
        let first = p.pick(&peer, 1);
        assert_eq!(first, vec![Block { index: 2, begin: 0, length: BLOCK }]);
        let next = p.pick(&peer, 1);
        assert_eq!(next[0].index, 2);
        assert_eq!(next[0].begin, BLOCK);
    }

    #[test]
    fn last_block_is_short() {
        let mut p = picker(1);
        let blocks = p.pick(&Bitfield::full(1), 10);
        assert_eq!(blocks.len(), 2);
        assert_eq!(blocks[1].length, BLOCK - 100);
    }

    #[test]
    fn completes_and_verifies() {
        let mut p = picker(1);
        let peer = Bitfield::full(1);
        let blocks = p.pick(&peer, 10);
        assert_eq!(p.received(&blocks[0]), Received::More);
        assert_eq!(p.received(&blocks[0]), Received::Ignored);
        assert_eq!(p.received(&blocks[1]), Received::Complete);
        p.verified(0, false);
        assert_eq!(p.pick(&peer, 10).len(), 2);
        p.received(&blocks[0]);
        p.received(&blocks[1]);
        p.verified(0, true);
        assert!(p.finished());
        assert_eq!(p.left(), 0);
    }

    #[test]
    fn blocks_that_were_not_saved_come_back() {
        let mut p = picker(1);
        let peer = Bitfield::full(1);
        let blocks = p.pick(&peer, 10);
        p.received(&blocks[0]);
        assert_eq!(p.received(&blocks[1]), Received::Complete);
        assert!(!p.needed(0));
        p.lost(&blocks[1]);
        assert!(p.needed(0));
        assert_eq!(p.pick(&peer, 10), vec![blocks[1]]);
        assert_eq!(p.received(&blocks[1]), Received::Complete);
    }

    #[test]
    fn ignores_blocks_of_the_wrong_size() {
        let mut p = picker(2);
        let blocks = p.pick(&Bitfield::full(2), 10);
        let long = Block { length: BLOCK * 2, ..blocks[1] };
        let short = Block { length: 10, ..blocks[0] };
        assert_eq!(p.received(&long), Received::Ignored);
        assert_eq!(p.received(&short), Received::Ignored);
        assert_eq!(p.received(&blocks[0]), Received::More);
    }

    #[test]
    fn released_blocks_come_back_and_endgame_duplicates() {
        let mut p = picker(1);
        let peer = Bitfield::full(1);
        let a = p.pick(&peer, 10);
        let mine: HashSet<Block> = a.iter().copied().collect();
        assert!(p.pick(&peer, 10).is_empty());
        assert!(p.endgame_pick(&peer, &mine, 10).is_empty());
        let dup = p.endgame_pick(&peer, &HashSet::new(), 10);
        assert_eq!(dup.len(), 2);
        assert!(p.endgame_pick(&peer, &HashSet::new(), 10).is_empty());
        p.release(&a[0]);
        p.release(&dup[0]);
        assert_eq!(p.pick(&peer, 1), vec![a[0]]);
    }
}
