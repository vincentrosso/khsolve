// the betting tree for 2 to 6 players. Cards are not in the tree: a street that ends leads straight to the first
// decision of the next street, and the solver keys what it learns there by a hand bucket.
use std::collections::HashMap;

pub const MAXP: usize = 6;
pub const MAXA: usize = 8;
pub const FOLD_END: u32 = 0; // everybody but one has folded
pub const SHOWDOWN: u32 = 1; // cards decide (after the river, or betting is over because of all-ins)
pub const ROOT: u32 = 2;

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Kind {
    Fold,
    Check,
    Call,
    Bet,
    Raise,
    AllIn,
}

#[derive(Clone, Copy, Debug)]
pub enum Size {
    PotFrac(f64), // a bet: share of the pot; a raise: share of the pot after calling
    Mult(f64),    // raises only: a multiple of the bet being raised
    AllIn,
}

pub fn parse_sizes(s: &str) -> Result<Vec<Size>, String> {
    let mut v = Vec::new();
    for t in s.split(',').map(|t| t.trim()).filter(|t| !t.is_empty()) {
        if t.eq_ignore_ascii_case("a") {
            v.push(Size::AllIn);
        } else if let Some(x) = t.strip_suffix('%') {
            v.push(Size::PotFrac(x.parse::<f64>().map_err(|_| format!("size {t}"))? / 100.0));
        } else if let Some(x) = t.strip_suffix('x') {
            v.push(Size::Mult(x.parse::<f64>().map_err(|_| format!("size {t}"))?));
        } else {
            return Err(format!("size {t}: want 33%, 3x or a"));
        }
    }
    Ok(v)
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub struct State {
    pub street: u8,  // 0 flop, 1 turn, 2 river
    pub next: u8,    // seat to act
    pub pending: u8, // players who must still act before the street ends
    pub raises: u8,  // bets and raises made on this street
    pub folded: u8,  // bit per seat
    pub allin: u8,
    pub cur_bet: i32,           // the highest street commitment
    pub contrib: [i32; MAXP],   // chips put in since the start of the solve
    pub commit: [i32; MAXP],    // chips put in on this street
    pub stack: [i32; MAXP],     // chips behind
}

pub enum Step {
    Next(State),
    FoldEnd(State),
    Showdown(State),
}

pub struct Config {
    pub n: usize,
    pub pot: i32,
    pub bets: [Vec<Size>; 3],
    pub raises: [Vec<Size>; 3],
    pub raise_cap: u8,  // raises allowed on a street after the opening bet
    pub allin_thr: f64, // an all-in is offered when the stack is at most this many pots
}

const FORCE_ALLIN: f64 = 0.8; // a size that takes this share of the stack becomes all-in

impl Config {
    /// the first decision of the street the solve starts on (0 flop, 1 turn, 2 river)
    pub fn start(&self, stacks: &[i32], street: u8) -> State {
        let mut stack = [0; MAXP];
        stack[..self.n].copy_from_slice(stacks);
        State { street, next: 0, pending: self.n as u8, raises: 0, folded: 0, allin: 0, cur_bet: 0, contrib: [0; MAXP], commit: [0; MAXP], stack }
    }

    pub fn pot_now(&self, s: &State) -> i32 {
        self.pot + s.contrib[..self.n].iter().sum::<i32>()
    }

    /// what the player to act may do, with the chips each action puts in
    pub fn actions(&self, s: &State) -> Vec<(Kind, i32)> {
        let p = s.next as usize;
        let (stack, to_call, pot) = (s.stack[p], s.cur_bet - s.commit[p], self.pot_now(s));
        let st = s.street as usize;
        let mut v: Vec<(Kind, i32)> = Vec::new();
        let push = |v: &mut Vec<(Kind, i32)>, k: Kind, add: i32| {
            let (k, add) = if add as f64 >= FORCE_ALLIN * stack as f64 { (Kind::AllIn, stack) } else { (k, add) };
            if !v.iter().any(|x| x.1 == add && matches!(x.0, Kind::Bet | Kind::Raise | Kind::AllIn)) {
                v.push((k, add));
            }
        };
        if to_call <= 0 {
            v.push((Kind::Check, 0));
            for z in &self.bets[st] {
                match z {
                    Size::PotFrac(f) => push(&mut v, Kind::Bet, ((f * pot as f64).round() as i32).max(1)),
                    Size::AllIn => push(&mut v, Kind::AllIn, stack),
                    Size::Mult(_) => {}
                }
            }
            if !self.bets[st].is_empty() && stack as f64 <= self.allin_thr * pot as f64 {
                push(&mut v, Kind::AllIn, stack);
            }
        } else {
            v.push((Kind::Fold, 0));
            v.push((Kind::Call, to_call.min(stack)));
            // a raise needs chips beyond the call, room under the cap, and somebody left who can answer it
            let answer = (0..self.n).any(|q| q != p && s.folded >> q & 1 == 0 && s.stack[q] > 0);
            if stack > to_call && s.raises <= self.raise_cap && answer {
                for z in &self.raises[st] {
                    let to = match z {
                        Size::Mult(m) => (m * s.cur_bet as f64).round() as i32,
                        Size::PotFrac(f) => s.cur_bet + (f * (pot + to_call) as f64).round() as i32,
                        Size::AllIn => s.commit[p] + stack,
                    };
                    push(&mut v, Kind::Raise, to.max(2 * s.cur_bet) - s.commit[p]);
                }
                if !self.raises[st].is_empty() && stack as f64 <= self.allin_thr * (pot + to_call) as f64 {
                    push(&mut v, Kind::AllIn, stack);
                }
            }
        }
        assert!(v.len() <= MAXA, "more than {MAXA} actions at one decision");
        v
    }

    pub fn apply(&self, s: &State, k: Kind, add: i32) -> Step {
        let mut t = *s;
        let p = s.next as usize;
        let bit = 1u8 << p;
        t.contrib[p] += add;
        t.commit[p] += add;
        t.stack[p] -= add;
        if t.stack[p] == 0 && k != Kind::Fold && k != Kind::Check {
            t.allin |= bit;
        }
        match k {
            Kind::Fold => {
                t.folded |= bit;
                t.pending -= 1;
            }
            Kind::Check | Kind::Call => t.pending -= 1,
            Kind::Bet | Kind::Raise | Kind::AllIn => {
                t.cur_bet = t.commit[p];
                t.raises += 1;
                t.pending = (0..self.n).filter(|&q| q != p && (t.folded | t.allin) >> q & 1 == 0).count() as u8;
            }
        }
        if self.n - t.folded.count_ones() as usize == 1 {
            return Step::FoldEnd(t);
        }
        let can_act = |t: &State, q: usize| (t.folded | t.allin) >> q & 1 == 0;
        if t.pending == 0 {
            let active = (0..self.n).filter(|&q| can_act(&t, q)).count();
            if t.street == 2 || active <= 1 {
                return Step::Showdown(t);
            }
            t.street += 1;
            t.commit = [0; MAXP];
            t.cur_bet = 0;
            t.raises = 0;
            t.pending = active as u8;
            t.next = (0..self.n).find(|&q| can_act(&t, q)).unwrap() as u8;
            return Step::Next(t);
        }
        let mut q = (p + 1) % self.n;
        while !can_act(&t, q) {
            q = (q + 1) % self.n;
        }
        t.next = q as u8;
        Step::Next(t)
    }

    /// x, c, f, b<to>, r<to>, a<to>: "to" is the player's total on this street after the action
    pub fn label(&self, s: &State, k: Kind, add: i32) -> String {
        let to = s.commit[s.next as usize] + add;
        match k {
            Kind::Fold => "f".into(),
            Kind::Check => "x".into(),
            Kind::Call => "c".into(),
            Kind::Bet => format!("b{to}"),
            Kind::Raise => format!("r{to}"),
            Kind::AllIn => format!("a{to}"),
        }
    }
}

/// how big the tree is, found without building it (equal betting states are counted once and reused)
#[derive(Clone, Copy, Default, Debug)]
pub struct Counts {
    pub dec: [u64; 3],            // decisions per street
    pub act: [[u64; MAXP]; 3],    // actions summed over decisions, per street and seat
    pub term: u64,
}

impl Counts {
    fn add(&mut self, o: &Counts) {
        for i in 0..3 {
            self.dec[i] += o.dec[i];
        }
        for st in 0..3 {
            for i in 0..MAXP {
                self.act[st][i] += o.act[st][i];
            }
        }
        self.term += o.term;
    }
    pub fn edges(&self) -> u64 {
        self.act.iter().flatten().sum::<u64>()
    }
    /// actions on one street, summed over decisions and seats
    pub fn street_acts(&self, st: usize) -> u64 {
        self.act[st].iter().sum()
    }
}

pub fn count(cfg: &Config, s: &State, memo: &mut HashMap<State, Counts>) -> Counts {
    if let Some(c) = memo.get(s) {
        return *c;
    }
    let acts = cfg.actions(s);
    let mut c = Counts::default();
    c.dec[s.street as usize] = 1;
    c.act[s.street as usize][s.next as usize] = acts.len() as u64;
    for (k, add) in acts {
        match cfg.apply(s, k, add) {
            Step::Next(t) => {
                let sub = count(cfg, &t, memo);
                c.add(&sub)
            }
            _ => c.term += 1,
        }
    }
    memo.insert(*s, c);
    c
}

#[derive(Clone, Copy)]
pub struct Node {
    pub player: u8,
    pub street: u8,
    pub nact: u8,
    pub first_edge: u32,
    pub offset: u64, // where this decision's rows start in the solver's tables
}

#[derive(Clone, Copy)]
pub struct Edge {
    pub child: u32,
    pub add: i32,
    pub fold: bool,
}

pub struct Tree {
    pub nodes: Vec<Node>,
    pub edges: Vec<Edge>,
}

impl Tree {
    pub fn build(cfg: &Config, start: &State) -> Tree {
        let blank = Node { player: 0, street: 0, nact: 0, first_edge: 0, offset: 0 };
        let mut t = Tree { nodes: vec![blank, blank], edges: Vec::new() };
        t.grow(cfg, start);
        t
    }

    fn grow(&mut self, cfg: &Config, s: &State) -> u32 {
        let idx = self.nodes.len() as u32;
        let acts = cfg.actions(s);
        let fe = self.edges.len();
        self.nodes.push(Node { player: s.next, street: s.street, nact: acts.len() as u8, first_edge: fe as u32, offset: 0 });
        for &(k, add) in &acts {
            self.edges.push(Edge { child: 0, add, fold: k == Kind::Fold });
        }
        for (i, &(k, add)) in acts.iter().enumerate() {
            let child = match cfg.apply(s, k, add) {
                Step::Next(t) => self.grow(cfg, &t),
                Step::FoldEnd(_) => FOLD_END,
                Step::Showdown(_) => SHOWDOWN,
            };
            self.edges[fe + i].child = child;
        }
        idx
    }

    /// gives every decision its place in the tables; rows(seat, street) = hands on the starting street, buckets later
    pub fn layout(&mut self, rows: impl Fn(usize, usize) -> u64) -> u64 {
        let mut off = 0u64;
        for nd in self.nodes.iter_mut().skip(2) {
            nd.offset = off;
            off += rows(nd.player as usize, nd.street as usize) * nd.nact as u64;
        }
        off
    }
}
