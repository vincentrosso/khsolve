// external-sampling Monte Carlo CFR for any number of players.
//
// One iteration = for each player in turn: deal everybody a hand from their range and deal the cards still to come,
// then walk the tree trying EVERY action at that player's decisions and ONE sampled action at everybody else's.
// Regrets are stored per (decision, hand) on the street the solve starts on (flop, turn or river) and per
// (decision, hand bucket) on the streets after it (or, for a turn start with river_exact, per (decision, river card,
// hand) on the river).
//
// The average strategy is collected by separate cheap walks (see avg_pass) so that with three or more players it is
// weighted by the player's own reach only.
use crate::cards::{eval, Card};
use crate::tree::{Tree, FOLD_END, MAXA, MAXP, ROOT, SHOWDOWN};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering::Relaxed};
use std::time::Instant;

/// a table of f32 that several threads read and write without locks (lost updates are accepted, as in Pluribus)
pub struct Table {
    _buf: Vec<u32>,
    ptr: *const AtomicU32,
    pub len: usize,
}
unsafe impl Sync for Table {}
unsafe impl Send for Table {}
impl Table {
    pub fn new(len: usize) -> Table {
        let mut buf = vec![0u32; len]; // zeroed pages: memory is only really taken where the solve goes
        let ptr = buf.as_mut_ptr() as *const AtomicU32;
        Table { _buf: buf, ptr, len }
    }
    #[inline]
    pub fn get(&self, i: usize) -> f32 {
        debug_assert!(i < self.len);
        f32::from_bits(unsafe { &*self.ptr.add(i) }.load(Relaxed))
    }
    #[inline]
    fn add(&self, i: usize, x: f32) {
        debug_assert!(i < self.len);
        let a = unsafe { &*self.ptr.add(i) };
        a.store((f32::from_bits(a.load(Relaxed)) + x).to_bits(), Relaxed);
    }
}

pub struct Rng([u64; 4]);
impl Rng {
    pub fn new(seed: u64) -> Rng {
        let mut z = seed;
        let mut next = || {
            z = z.wrapping_add(0x9e3779b97f4a7c15);
            let mut x = z;
            x = (x ^ (x >> 30)).wrapping_mul(0xbf58476d1ce4e5b9);
            x = (x ^ (x >> 27)).wrapping_mul(0x94d049bb133111eb);
            x ^ (x >> 31)
        };
        Rng([next(), next(), next(), next()])
    }
    #[inline]
    pub fn u64(&mut self) -> u64 {
        let s = &mut self.0;
        let r = s[0].wrapping_add(s[3]).rotate_left(23).wrapping_add(s[0]);
        let t = s[1] << 17;
        s[2] ^= s[0];
        s[3] ^= s[1];
        s[1] ^= s[2];
        s[0] ^= s[3];
        s[2] ^= t;
        s[3] = s[3].rotate_left(45);
        r
    }
    #[inline]
    pub fn f32(&mut self) -> f32 {
        (self.u64() >> 40) as f32 / (1u64 << 24) as f32
    }
    #[inline]
    pub fn below(&mut self, n: usize) -> usize {
        ((self.u64() >> 32) as usize * n) >> 32
    }
}

#[derive(Clone)]
pub struct Hand {
    pub c: [Card; 2],
    pub w: f32,
    pub uid: usize, // its place in the pool of every hand any player holds
}

pub struct Solver {
    pub n: usize,
    pub pot: i32,
    pub board: Vec<Card>, // 3, 4 or 5 cards
    pub start: usize,     // the street the solve starts on: 0 flop, 1 turn, 2 river
    pub tree: Tree,
    pub hands: Vec<Vec<Hand>>,
    cum: Vec<Vec<f32>>,
    pub regret: Table,
    pub strat: Table,
    #[allow(dead_code)]
    pub tb: usize,
    #[allow(dead_code)]
    pub rb: usize,
    pool: usize,
    turn_bucket: Vec<u8>,  // [turn card][uid]; flop starts only
    river_bucket: Vec<u8>, // flop start: [turn card * 52 + river card][uid]; turn start: [river card][uid]
    pub linear: bool,
    pub avg_paths: usize,
    /// turn start only: the river has a row per hand per river card instead of a row per bucket
    pub river_exact: bool,
    river_slot: [u8; 52], // a river card's place among the cards that are not on the board
}

/// one deal: everybody's hand, the turn and the river, and what each player's table row is on each street
struct Deal {
    rows: [[u32; 3]; MAXP],
    rank: [u32; MAXP],
}

#[derive(Default, Clone)]
pub struct Stats {
    pub iters: u64,
    pub visits: u64,       // decisions and endings touched by the regret walks
    pub ev: [f64; MAXP],   // weighted sum of each player's sampled value at the root
    pub ev_w: f64,
}

impl Solver {
    #[allow(clippy::too_many_arguments)]
    pub fn new(n: usize, pot: i32, board: &[Card], mut tree: Tree, ranges: Vec<Vec<(Card, Card, f32)>>, tb: usize, rb: usize, linear: bool, avg_paths: usize, river_exact: bool) -> Solver {
        // the pool: every distinct hand, weighted by how often anybody holds it
        let mut pool: Vec<([Card; 2], f32)> = Vec::new();
        let mut hands = Vec::new();
        let mut cum = Vec::new();
        for r in &ranges {
            let tot: f32 = r.iter().map(|h| h.2).sum();
            let (mut hs, mut cs, mut acc) = (Vec::new(), Vec::new(), 0.0f32);
            for &(a, b, w) in r {
                let uid = match pool.iter().position(|p| p.0 == [a, b]) {
                    Some(i) => {
                        pool[i].1 += w / tot;
                        i
                    }
                    None => {
                        pool.push(([a, b], w / tot));
                        pool.len() - 1
                    }
                };
                acc += w / tot;
                hs.push(Hand { c: [a, b], w, uid });
                cs.push(acc);
            }
            hands.push(hs);
            cum.push(cs);
        }
        let np = pool.len();
        let start = board.len() - 3;
        // river bucket: where the hand stands among the pool on that final board (share of the pool it beats, ties half).
        // turn bucket: where its average river standing ranks among the pool on that turn card.
        // A turn start has one bucket table (per river card); a river start has none: every row is an exact hand.
        let river_exact = river_exact && start == 1;
        let mut river_slot = [0u8; 52];
        let live = (0..52u8).filter(|c| !board.contains(c)).enumerate().map(|(i, c)| river_slot[c as usize] = i as u8).count();
        let mut river_bucket = vec![0u8; if river_exact { 0 } else { [52 * 52, 52, 0][start] * np }];
        let mut turn_bucket = vec![0u8; if start == 0 { 52 * np } else { 0 }];
        let mut ehs = vec![0f32; if start == 0 { 52 * np } else { 0 }];
        let dead = |c: Card| board.contains(&c);
        let mut order: Vec<(u32, usize)> = Vec::with_capacity(np);
        let mut pct = vec![0f32; np];
        if start == 1 && !river_exact {
            for r in 0..52u8 {
                if dead(r) {
                    continue;
                }
                order.clear();
                for (i, (c, _)) in pool.iter().enumerate() {
                    if !c.contains(&r) {
                        order.push((eval(&[board[0], board[1], board[2], board[3], r, c[0], c[1]]), i));
                    }
                }
                order.sort_unstable();
                percentiles(&order, |i| pool[i].1, &mut pct);
                for &(_, i) in &order {
                    river_bucket[r as usize * np + i] = ((pct[i] * rb as f32) as usize).min(rb - 1) as u8;
                }
            }
        }
        for t in (0..52u8).filter(|_| start == 0) {
            if dead(t) {
                continue;
            }
            for r in 0..t {
                if dead(r) {
                    continue;
                }
                order.clear();
                for (i, (c, _)) in pool.iter().enumerate() {
                    if c.contains(&t) || c.contains(&r) {
                        continue;
                    }
                    order.push((eval(&[board[0], board[1], board[2], t, r, c[0], c[1]]), i));
                }
                order.sort_unstable();
                percentiles(&order, |i| pool[i].1, &mut pct);
                for &(_, i) in &order {
                    let b = ((pct[i] * rb as f32) as usize).min(rb - 1) as u8;
                    river_bucket[(t as usize * 52 + r as usize) * np + i] = b;
                    river_bucket[(r as usize * 52 + t as usize) * np + i] = b;
                    ehs[t as usize * np + i] += pct[i];
                    ehs[r as usize * np + i] += pct[i];
                }
            }
        }
        let mut order_f: Vec<(u32, usize)> = Vec::with_capacity(np);
        for t in (0..52u8).filter(|_| start == 0) {
            if dead(t) {
                continue;
            }
            order_f.clear();
            for (i, (c, _)) in pool.iter().enumerate() {
                if !c.contains(&t) {
                    // every hand sees the same number of rivers, so the sum ranks like the average
                    order_f.push(((ehs[t as usize * np + i] * 1000.0) as u32, i));
                }
            }
            order_f.sort_unstable();
            percentiles(&order_f, |i| pool[i].1, &mut pct);
            for &(_, i) in &order_f {
                turn_bucket[t as usize * np + i] = ((pct[i] * tb as f32) as usize).min(tb - 1) as u8;
            }
        }
        let size = tree.layout(|p, st| match st {
            s if s == start => hands[p].len() as u64,
            1 => tb as u64,
            _ if river_exact => (live * hands[p].len()) as u64,
            _ => rb as u64,
        }) as usize;
        Solver { n, pot, board: board.to_vec(), start, tree, hands, cum, regret: Table::new(size), strat: Table::new(size), tb, rb, pool: np, turn_bucket, river_bucket, linear, avg_paths, river_exact, river_slot }
    }

    pub fn table_bytes(&self) -> u64 {
        self.regret.len as u64 * 8
    }
    pub fn aux_bytes(&self) -> u64 {
        (self.tree.nodes.len() * std::mem::size_of::<crate::tree::Node>() + self.tree.edges.len() * std::mem::size_of::<crate::tree::Edge>() + self.river_bucket.len() + self.turn_bucket.len()) as u64
    }

    /// the table row of a hand at a street (the starting street or later), given the turn and river cards
    pub fn row(&self, p: usize, h: usize, street: usize, turn: Card, river: Card) -> usize {
        let uid = self.hands[p][h].uid;
        match street {
            s if s == self.start => h,
            1 => self.turn_bucket[turn as usize * self.pool + uid] as usize,
            _ if self.river_exact => self.river_slot[river as usize] as usize * self.hands[p].len() + h,
            _ if self.start == 0 => self.river_bucket[(turn as usize * 52 + river as usize) * self.pool + uid] as usize,
            _ => self.river_bucket[river as usize * self.pool + uid] as usize,
        }
    }

    /// every player's hand (its place in that player's range) by rejection: each drawn in proportion to its weight,
    /// the whole draw thrown away when two players' hands share a card. Returns the cards used, board included.
    pub fn pick_hands(&self, rng: &mut Rng) -> ([usize; MAXP], u64) {
        let bmask = self.board.iter().fold(0u64, |m, &c| m | 1 << c);
        let mut pick = [0usize; MAXP];
        let mut used;
        loop {
            used = bmask;
            let mut ok = true;
            for p in 0..self.n {
                let x = rng.f32() * self.cum[p][self.cum[p].len() - 1];
                let i = self.cum[p].partition_point(|&c| c <= x).min(self.cum[p].len() - 1);
                let h = &self.hands[p][i];
                let m = 1u64 << h.c[0] | 1u64 << h.c[1];
                if used & m != 0 {
                    ok = false;
                    break;
                }
                used |= m;
                pick[p] = i;
            }
            if ok {
                break;
            }
        }
        (pick, used)
    }

    fn deal(&self, rng: &mut Rng) -> Deal {
        let (pick, mut used) = self.pick_hands(rng);
        let mut card = || loop {
            let c = rng.below(52) as u8;
            if used >> c & 1 == 0 {
                used |= 1 << c;
                return c;
            }
        };
        let (t, r) = match self.start {
            0 => {
                let t = card();
                (t, card())
            }
            1 => (self.board[3], card()),
            _ => (self.board[3], self.board[4]),
        };
        let mut d = Deal { rows: [[0; 3]; MAXP], rank: [0; MAXP] };
        for p in 0..self.n {
            let h = &self.hands[p][pick[p]];
            d.rank[p] = eval(&[self.board[0], self.board[1], self.board[2], t, r, h.c[0], h.c[1]]);
            for st in self.start..3 {
                d.rows[p][st] = self.row(p, pick[p], st, t, r) as u32;
            }
        }
        d
    }

    /// what the cards give player `me`: side pots are split by how much each player still in has put in
    fn showdown(&self, me: usize, contrib: &[i32; MAXP], folded: u8, rank: &[u32; MAXP]) -> f32 {
        if folded >> me & 1 == 1 {
            return -(contrib[me] as f32);
        }
        let alive = |p: usize| folded >> p & 1 == 0;
        let mut won = 0f32;
        let mut prev = -1i32;
        loop {
            let Some(lvl) = (0..self.n).filter(|&p| alive(p) && contrib[p] > prev).map(|p| contrib[p]).min() else { break };
            let lo = prev.max(0);
            let mut layer: i32 = (0..self.n).map(|p| contrib[p].min(lvl) - contrib[p].min(lo)).sum();
            if prev < 0 {
                layer += self.pot;
            }
            let best = (0..self.n).filter(|&p| alive(p) && contrib[p] >= lvl).map(|p| rank[p]).max().unwrap();
            if contrib[me] >= lvl && rank[me] == best {
                let k = (0..self.n).filter(|&p| alive(p) && contrib[p] >= lvl && rank[p] == best).count();
                won += layer as f32 / k as f32;
            }
            prev = lvl;
        }
        won - contrib[me] as f32
    }

    #[inline]
    fn sigma(&self, base: usize, na: usize, out: &mut [f32; MAXA]) {
        let mut sum = 0f32;
        for a in 0..na {
            let r = self.regret.get(base + a).max(0.0);
            out[a] = r;
            sum += r;
        }
        if sum > 0.0 {
            for x in out[..na].iter_mut() {
                *x /= sum;
            }
        } else {
            for x in out[..na].iter_mut() {
                *x = 1.0 / na as f32;
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn walk(&self, node: u32, me: usize, d: &Deal, contrib: [i32; MAXP], folded: u8, w: f32, rng: &mut Rng, visits: &mut u64) -> f32 {
        *visits += 1;
        if folded >> me & 1 == 1 {
            return -(contrib[me] as f32); // nothing that happens after my fold changes what I lose
        }
        if node == FOLD_END {
            if folded >> me & 1 == 1 {
                return -(contrib[me] as f32);
            }
            return (self.pot + contrib[..self.n].iter().sum::<i32>() - contrib[me]) as f32;
        }
        if node == SHOWDOWN {
            return self.showdown(me, &contrib, folded, &d.rank);
        }
        let nd = &self.tree.nodes[node as usize];
        let (p, na) = (nd.player as usize, nd.nact as usize);
        let base = nd.offset as usize + d.rows[p][nd.street as usize] as usize * na;
        let mut s = [0f32; MAXA];
        self.sigma(base, na, &mut s);
        let edges = &self.tree.edges[nd.first_edge as usize..nd.first_edge as usize + na];
        let step = |a: usize| {
            let mut c = contrib;
            c[p] += edges[a].add;
            (c, if edges[a].fold { folded | 1 << p } else { folded })
        };
        if p == me {
            let mut v = [0f32; MAXA];
            let mut nv = 0f32;
            for a in 0..na {
                let (c, f) = step(a);
                v[a] = self.walk(edges[a].child, me, d, c, f, w, rng, visits);
                nv += s[a] * v[a];
            }
            for a in 0..na {
                self.regret.add(base + a, w * (v[a] - nv));
            }
            nv
        } else {
            let a = sample(&s, na, rng);
            let (c, f) = step(a);
            self.walk(edges[a].child, me, d, c, f, w, rng, visits)
        }
    }

    /// one path for the average strategy of player `me`: `me` plays the current strategy and it is added to the
    /// sum at each of its decisions; the others act uniformly at random. How often a decision is reached then
    /// depends on `me`'s own play and on fixed numbers only, which is the weighting the average needs. (Adding it
    /// along the regret walks, the usual two-player shortcut, would also weight by the third player's play.)
    fn avg_pass(&self, me: usize, d: &Deal, w: f32, rng: &mut Rng) {
        let mut node = ROOT;
        let mut s = [0f32; MAXA];
        while node >= ROOT {
            let nd = &self.tree.nodes[node as usize];
            let (p, na) = (nd.player as usize, nd.nact as usize);
            let a = if p == me {
                let base = nd.offset as usize + d.rows[p][nd.street as usize] as usize * na;
                self.sigma(base, na, &mut s);
                for (a, x) in s[..na].iter().enumerate() {
                    self.strat.add(base + a, w * x);
                }
                sample(&s, na, rng)
            } else {
                rng.below(na)
            };
            node = self.tree.edges[nd.first_edge as usize + a].child;
        }
    }

    /// runs until max_iter iterations (over all threads) or max_ms; one thread and one seed give the same result
    pub fn run(&self, threads: usize, seed: u64, max_iter: u64, max_ms: u64) -> Stats {
        let t0 = Instant::now();
        let counter = AtomicU64::new(0);
        let stop = AtomicBool::new(false);
        let parts: Vec<Stats> = std::thread::scope(|sc| {
            let hs: Vec<_> = (0..threads)
                .map(|th| {
                    let (counter, stop) = (&counter, &stop);
                    sc.spawn(move || {
                        let mut rng = Rng::new(seed.wrapping_mul(0x2545f4914f6cdd1d).wrapping_add(th as u64 + 1));
                        let mut st = Stats::default();
                        loop {
                            if stop.load(Relaxed) {
                                break;
                            }
                            let t = counter.fetch_add(1, Relaxed);
                            if t >= max_iter {
                                break;
                            }
                            if t % 64 == 0 && t0.elapsed().as_millis() as u64 >= max_ms {
                                stop.store(true, Relaxed);
                                break;
                            }
                            let w = if self.linear { (t + 1) as f32 } else { 1.0 };
                            for me in 0..self.n {
                                let d = self.deal(&mut rng);
                                let v = self.walk(ROOT, me, &d, [0; MAXP], 0, w, &mut rng, &mut st.visits);
                                st.ev[me] += (w * v) as f64;
                                for _ in 0..self.avg_paths {
                                    let d = self.deal(&mut rng);
                                    self.avg_pass(me, &d, w, &mut rng);
                                }
                            }
                            st.ev_w += w as f64;
                            st.iters += 1;
                        }
                        st
                    })
                })
                .collect();
            hs.into_iter().map(|h| h.join().unwrap()).collect()
        });
        let mut all = Stats::default();
        for s in parts {
            all.iters += s.iters;
            all.visits += s.visits;
            all.ev_w += s.ev_w;
            for p in 0..MAXP {
                all.ev[p] += s.ev[p];
            }
        }
        all
    }

    /// the average strategy at a decision for one table row; None when that row was never reached
    pub fn average(&self, node: u32, row: usize) -> Option<Vec<f32>> {
        let nd = &self.tree.nodes[node as usize];
        let na = nd.nact as usize;
        let base = nd.offset as usize + row * na;
        let v: Vec<f32> = (0..na).map(|a| self.strat.get(base + a)).collect();
        let sum: f32 = v.iter().sum();
        if sum > 0.0 {
            Some(v.iter().map(|x| x / sum).collect())
        } else {
            None
        }
    }
}

#[inline]
fn sample(s: &[f32; MAXA], na: usize, rng: &mut Rng) -> usize {
    let x = rng.f32();
    let mut acc = 0f32;
    for (a, p) in s[..na].iter().enumerate() {
        acc += p;
        if x < acc {
            return a;
        }
    }
    na - 1
}

/// for a list sorted by strength: each item's share of the total weight that is below it, plus half its ties
fn percentiles(sorted: &[(u32, usize)], w: impl Fn(usize) -> f32, out: &mut [f32]) {
    let total: f32 = sorted.iter().map(|&(_, i)| w(i)).sum();
    let (mut below, mut i) = (0f32, 0usize);
    while i < sorted.len() {
        let mut j = i;
        let mut tie = 0f32;
        while j < sorted.len() && sorted[j].0 == sorted[i].0 {
            tie += w(sorted[j].1);
            j += 1;
        }
        for &(_, k) in &sorted[i..j] {
            out[k] = (below + tie / 2.0) / total;
        }
        below += tie;
        i = j;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cards::hand_from_str;
    use crate::tree::Config;

    /// the sampler alone: a hand with weight 0.25 comes a quarter as often as one with weight 1
    #[test]
    fn weights_steer_the_deal() {
        let cfg = Config { n: 2, pot: 100, bets: [vec![], vec![], vec![]], raises: [vec![], vec![], vec![]], raise_cap: 0, allin_thr: 0.0 };
        let board: Vec<Card> = ["2c", "3d", "7h", "9s", "Kc"].iter().map(|c| crate::cards::card_from_str(c).unwrap()).collect();
        let h = |s: &str, w: f32| {
            let (a, b) = hand_from_str(s).unwrap();
            (a, b, w)
        };
        // seat 0: a full-weight hand, a quarter-weight hand, and a full-weight hand that shares a card with seat 1
        let ranges = vec![vec![h("KdKh", 1.0), h("QdJd", 0.25), h("AcQh", 1.0)], vec![h("AcAd", 1.0), h("8s8h", 1.0)]];
        let tree = Tree::build(&cfg, &cfg.start(&[1000, 1000], 2));
        let sv = Solver::new(2, 100, &board, tree, ranges, 1, 1, true, 1, false);
        let mut rng = Rng::new(7);
        let (mut n, mut blocked) = ([0u32; 3], [0u32; 2]);
        for _ in 0..400_000 {
            let (pick, _) = sv.pick_hands(&mut rng);
            n[pick[0]] += 1;
            if pick[0] == 2 {
                blocked[pick[1]] += 1;
            }
        }
        // 400,000 draws: the ratio's standard error is about 0.001, so 0.01 is ten of them
        let ratio = n[1] as f64 / n[0] as f64;
        assert!((ratio - 0.25).abs() < 0.01, "weight 0.25 against 1 was dealt at a ratio of {ratio}");
        // AcQh can only meet 8s8h (AcAd holds the ace of clubs), so it comes half as often as KdKh
        assert_eq!(blocked[0], 0, "two players were dealt the same card");
        let half = n[2] as f64 / n[0] as f64;
        assert!((half - 0.5).abs() < 0.01, "a hand blocked by half the other range came at a ratio of {half}");
    }
}
