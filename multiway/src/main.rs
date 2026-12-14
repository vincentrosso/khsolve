// multiway: one spot with 2 to 6 players in, starting on the flop, the turn or the river (JSON on stdin), a Monte
// Carlo CFR strategy out (JSON on stdout).
// A feasibility prototype: see README.md for what is abstracted and what is not verified.
//
//   multiway < spots/tiny3.json            solve and print
//   multiway diff a.json b.json            how far apart two dumps are (same spot, different seeds)
mod cards;
mod cfr;
mod tree;

use cards::*;
use cfr::Solver;
use serde::Deserialize;
use serde_json::{json, Map, Value};
use std::collections::HashMap;
use std::io::Read;
use std::time::Instant;
use tree::*;

#[derive(Deserialize)]
struct Player {
    pos: String,
    range: Value,
    stack: Option<i32>,
}

#[derive(Deserialize)]
struct Spot {
    board: Vec<String>,
    players: Vec<Player>,
    pot: i32,
    stack: Option<i32>,
    #[serde(default)]
    history: Vec<String>,
    hand: Option<String>,
    bet: Option<String>,
    raise: Option<String>,
    sizes: Option<Map<String, Value>>,
    raise_cap: Option<u8>,
    allin_threshold: Option<f64>,
    turn_buckets: Option<usize>,
    river_buckets: Option<usize>,
    #[serde(default)]
    river_exact: bool,
    max_ms: Option<u64>,
    max_iter: Option<u64>,
    max_gb: Option<f64>,
    seed: Option<u64>,
    threads: Option<usize>,
    avg_paths: Option<usize>,
    linear: Option<bool>,
    #[serde(default)]
    dump: bool,
    #[serde(default)]
    ranges: bool,
    #[serde(default)]
    dry: bool,
}

fn fail(msg: String) -> ! {
    if cfg!(test) {
        panic!("{msg}");
    }
    println!("{}", json!({ "ok": false, "error": msg }));
    std::process::exit(0)
}

fn range_of(v: &Value, who: &str, board: &[Card]) -> Vec<(Card, Card, f32)> {
    let mut r = match v {
        Value::String(s) => parse_range(s).unwrap_or_else(|e| fail(format!("{who} range: {e}"))),
        Value::Object(m) => m
            .iter()
            .map(|(k, w)| {
                let (a, b) = hand_from_str(k).unwrap_or_else(|e| fail(format!("{who} range: {e}")));
                (a, b, w.as_f64().unwrap_or(0.0).clamp(0.0, 1.0) as f32)
            })
            .filter(|h| h.2 > 0.0)
            .collect(),
        _ => fail(format!("{who} range: a string or an object")),
    };
    r.retain(|h| !board.contains(&h.0) && !board.contains(&h.1));
    if r.is_empty() {
        fail(format!("{who} range: no hand left on this board"));
    }
    r
}

/// can every player be given a hand without two of them sharing a card? (the sampler would never finish otherwise)
fn can_deal(ranges: &[Vec<(Card, Card, f32)>], p: usize, used: u64) -> bool {
    p == ranges.len()
        || ranges[p].iter().any(|h| {
            let m = 1u64 << h.0 | 1u64 << h.1;
            used & m == 0 && can_deal(ranges, p + 1, used | m)
        })
}

fn r3(x: f64) -> f64 {
    (x * 1000.0).round() / 1000.0
}

/// a place in the solved game: the betting state, the tree node, the cards dealt, each player's range as it stands
#[derive(Clone)]
struct Walker {
    state: State,
    node: u32,
    due: bool, // a card must be dealt before anybody acts
    over: bool,
    turn: Card,
    river: Card,
    w: Vec<Vec<f32>>,
}

struct Game<'a> {
    cfg: &'a Config,
    sv: &'a Solver,
    pos: Vec<String>,
}

impl Game<'_> {
    fn row_strategy(&self, wk: &Walker, p: usize, h: usize) -> (Vec<f32>, bool) {
        let nd = &self.sv.tree.nodes[wk.node as usize];
        let row = self.sv.row(p, h, nd.street as usize, wk.turn, wk.river);
        match self.sv.average(wk.node, row) {
            Some(v) => (v, true),
            None => (vec![1.0 / nd.nact as f32; nd.nact as usize], false),
        }
    }

    fn labels(&self, wk: &Walker) -> Vec<String> {
        self.cfg.actions(&wk.state).iter().map(|&(k, add)| self.cfg.label(&wk.state, k, add)).collect()
    }

    fn play(&self, wk: &mut Walker, i: usize) {
        let p = wk.state.next as usize;
        for h in 0..self.sv.hands[p].len() {
            if wk.w[p][h] > 0.0 {
                wk.w[p][h] *= self.row_strategy(wk, p, h).0[i];
            }
        }
        let (k, add) = self.cfg.actions(&wk.state)[i];
        let street = wk.state.street;
        let nd = &self.sv.tree.nodes[wk.node as usize];
        wk.node = self.sv.tree.edges[nd.first_edge as usize + i].child;
        match self.cfg.apply(&wk.state, k, add) {
            Step::Next(s) => {
                wk.due = s.street > street;
                wk.state = s;
            }
            Step::FoldEnd(s) | Step::Showdown(s) => {
                wk.state = s;
                wk.over = true;
            }
        }
    }

    fn deal(&self, wk: &mut Walker, c: Card) -> Result<(), String> {
        if self.sv.board.contains(&c) || (wk.state.street == 2 && c == wk.turn) {
            return Err("that card is not in the deck here".into());
        }
        if wk.state.street == 1 {
            wk.turn = c
        } else {
            wk.river = c
        }
        for p in 0..self.sv.n {
            for (h, hd) in self.sv.hands[p].iter().enumerate() {
                if hd.c.contains(&c) {
                    wk.w[p][h] = 0.0;
                }
            }
        }
        wk.due = false;
        Ok(())
    }

    fn weights(&self, wk: &Walker, p: usize) -> Value {
        let mut m = Map::new();
        for (h, hd) in self.sv.hands[p].iter().enumerate() {
            if wk.w[p][h] >= 0.0005 {
                m.insert(hand_to_string(hd.c[0], hd.c[1]), json!(r3(wk.w[p][h] as f64)));
            }
        }
        Value::Object(m)
    }

    fn all_weights(&self, wk: &Walker, out: &mut Value) {
        let mut m = Map::new();
        for p in 0..self.sv.n {
            m.insert(self.pos[p].clone(), self.weights(wk, p));
        }
        out["ranges"] = Value::Object(m);
    }

    fn bets(&self, wk: &Walker) -> Vec<i32> {
        wk.state.contrib[..self.sv.n].to_vec()
    }

    /// what is played at the walker's decision: the actions, each one's share of the range, and per hand
    fn node(&self, wk: &Walker, hand: Option<&str>, all: bool) -> Value {
        let p = wk.state.next as usize;
        let labels = self.labels(wk);
        let hs = &self.sv.hands[p];
        let rows: Vec<(Vec<f32>, bool)> = (0..hs.len()).map(|h| self.row_strategy(wk, p, h)).collect();
        let tot: f32 = wk.w[p].iter().sum();
        let freq: Vec<f64> = (0..labels.len())
            .map(|a| if tot > 0.0 { (0..hs.len()).map(|h| rows[h].0[a] * wk.w[p][h]).sum::<f32>() as f64 / tot as f64 } else { 0.0 })
            .map(r3)
            .collect();
        let mut out = json!({ "player": self.pos[p], "seat": p, "actions": labels, "freq": freq, "bets": self.bets(wk) });
        let row = |h: usize| -> Vec<f64> { rows[h].0.iter().map(|x| r3(*x as f64)).collect() };
        if let Some(hstr) = hand {
            let found = hand_from_str(hstr).ok().and_then(|(a, b)| hs.iter().position(|x| x.c == [a, b]));
            out["hand"] = match found {
                Some(i) => json!({ "cards": hand_to_string(hs[i].c[0], hs[i].c[1]), "strategy": row(i), "weight": r3(wk.w[p][i] as f64), "visited": rows[i].1 }),
                None => json!({ "cards": hstr, "error": "not in this player's range here" }),
            };
        }
        if all {
            let (mut m, mut wm) = (Map::new(), Map::new());
            for (i, h) in hs.iter().enumerate() {
                if wk.w[p][i] > 0.0 {
                    let k = hand_to_string(h.c[0], h.c[1]);
                    m.insert(k.clone(), json!(row(i)));
                    wm.insert(k, json!(wk.w[p][i]));
                }
            }
            out["strategy"] = Value::Object(m);
            out["weights"] = Value::Object(wm);
        }
        out
    }

    /// every decision of the starting street, depth first; where that street ends, every range as it stands
    fn dump(&self, wk: &Walker, path: &mut Vec<String>, nodes: &mut Map<String, Value>) {
        let key = path.join(".");
        if wk.over || wk.due {
            let mut v = json!({ "ends": true, "bets": self.bets(wk) });
            self.all_weights(wk, &mut v);
            nodes.insert(key, v);
            return;
        }
        nodes.insert(key, self.node(wk, None, true));
        for (i, a) in self.labels(wk).iter().enumerate() {
            let mut next = wk.clone();
            self.play(&mut next, i);
            path.push(a.clone());
            self.dump(&next, path, nodes);
            path.pop();
        }
    }
}

/// the index of the action a history token means: the same kind, and for a bet the nearest size (as a ratio)
fn pick(labels: &[String], tok: &str) -> Result<usize, String> {
    let kind = |l: &String| l.as_bytes()[0];
    let hit = match tok.as_bytes()[0] {
        b'x' | b'c' | b'f' => labels.iter().position(|l| kind(l) == tok.as_bytes()[0]),
        b'a' if tok.len() == 1 => labels.iter().position(|l| kind(l) == b'a'),
        b'b' | b'r' | b'a' => {
            let want: f64 = tok[1..].parse().map_err(|_| format!("action {tok}: no amount"))?;
            let mut best: Option<(usize, f64)> = None;
            for (i, l) in labels.iter().enumerate() {
                if matches!(kind(l), b'b' | b'r' | b'a') {
                    let n: f64 = l[1..].parse().unwrap_or(1.0);
                    let d = (n.max(1.0) / want.max(1.0)).ln().abs();
                    if best.map_or(true, |(_, bd)| d < bd) {
                        best = Some((i, d));
                    }
                }
            }
            best.map(|(i, _)| i)
        }
        _ => None,
    };
    hit.ok_or_else(|| format!("action {tok} is not possible here: {labels:?}"))
}

/// action shares per decision in two dumps of one spot: the largest gap over every decision, the largest over the
/// decisions run a reaches at least 1% of the time (reach = the product of the shares of the actions that lead
/// there), the mean gap weighted by that reach, and how many decisions each of the two counts covers
fn freq_gaps(na: &Map<String, Value>, nb: &Map<String, Value>) -> (f64, f64, f64, u64, u64) {
    let (mut all, mut reached, mut wsum, mut w, mut n, mut n1) = (0f64, 0f64, 0f64, 0f64, 0u64, 0u64);
    for (key, x) in na {
        let (Some(fa), Some(fb)) = (x["freq"].as_array(), nb.get(key).and_then(|y| y["freq"].as_array())) else { continue };
        let gap = fa.iter().zip(fb).map(|(u, v)| (u.as_f64().unwrap_or(0.0) - v.as_f64().unwrap_or(0.0)).abs()).fold(0f64, f64::max);
        let (mut reach, mut prefix) = (1f64, String::new());
        for tok in key.split('.').filter(|t| !t.is_empty()) {
            let up = &na[&prefix];
            let i = up["actions"].as_array().and_then(|a| a.iter().position(|l| l.as_str() == Some(tok)));
            reach *= i.and_then(|i| up["freq"][i].as_f64()).unwrap_or(0.0);
            if !prefix.is_empty() {
                prefix.push('.');
            }
            prefix.push_str(tok);
        }
        all = all.max(gap);
        n += 1;
        if reach >= 0.01 {
            reached = reached.max(gap);
            n1 += 1;
        }
        wsum += reach * gap;
        w += reach;
    }
    (all, reached, if w > 0.0 { wsum / w } else { 0.0 }, n, n1)
}

/// two dumps of the same spot: how different the flop strategies are, as total variation per hand (0 = same, 1 = opposite)
fn diff(a: &str, b: &str) {
    let read = |p: &str| -> Value { serde_json::from_str(&std::fs::read_to_string(p).unwrap_or_else(|e| fail(format!("{p}: {e}")))).unwrap_or_else(|e| fail(format!("{p}: {e}"))) };
    let (va, vb) = (read(a), read(b));
    let (Some(na), Some(nb)) = (va["nodes"].as_object(), vb["nodes"].as_object()) else { fail("both files must be dumps (\"dump\": true)".into()) };
    let (mut sum, mut wsum, mut usum, mut ucount, mut worst, mut nodes) = (0f64, 0f64, 0f64, 0u64, 0f64, 0u64);
    let mut root = json!(null);
    let (f_all, f_1pct, f_mean, f_n, f_n1) = freq_gaps(na, nb);
    for (key, x) in na {
        let (Some(sa), Some(sb), Some(w)) = (x["strategy"].as_object(), nb.get(key).and_then(|y| y["strategy"].as_object()), x["weights"].as_object()) else { continue };
        nodes += 1;
        let (mut ns, mut nw, mut nmax) = (0f64, 0f64, 0f64);
        for (hand, ra) in sa {
            let (Some(ra), Some(rb)) = (ra.as_array(), sb.get(hand).and_then(|r| r.as_array())) else { continue };
            let tv = 0.5 * ra.iter().zip(rb).map(|(p, q)| (p.as_f64().unwrap_or(0.0) - q.as_f64().unwrap_or(0.0)).abs()).sum::<f64>();
            let hw = w.get(hand).and_then(|v| v.as_f64()).unwrap_or(0.0);
            ns += hw * tv;
            nw += hw;
            usum += tv;
            ucount += 1;
            nmax = nmax.max(tv);
        }
        sum += ns;
        wsum += nw;
        worst = worst.max(nmax);
        if key.is_empty() {
            let fd = x["freq"].as_array().zip(nb[key]["freq"].as_array()).map(|(p, q)| p.iter().zip(q).map(|(u, v)| (u.as_f64().unwrap() - v.as_f64().unwrap()).abs()).fold(0f64, f64::max));
            root = json!({ "tv_range_weighted": r3(if nw > 0.0 { ns / nw } else { 0.0 }), "tv_worst_hand": r3(nmax), "freq_max_abs_diff": fd });
        }
    }
    println!(
        "{}",
        json!({ "ok": true, "flop_decisions_compared": nodes, "root": root,
                "freq": { "decisions": f_n, "max_abs_diff": r3(f_all), "decisions_reached_1pct": f_n1, "max_abs_diff_reached_1pct": r3(f_1pct), "mean_abs_diff_reach_weighted": r3(f_mean) },
                "all_flop": { "tv_reach_weighted": r3(if wsum > 0.0 { sum / wsum } else { 0.0 }), "tv_plain_mean": r3(if ucount > 0 { usum / ucount as f64 } else { 0.0 }), "tv_worst_hand": r3(worst) },
                "note": "tv = half the summed absolute difference of a hand's action probabilities; reach-weighted uses the acting player's own range weight at that decision (run a). freq = action shares per decision: the largest gap between the runs over every decision, over those run a reaches at least 1% of the time, and the mean weighted by that reach. The decisions are those of the street the solve starts on, whatever the key names say" })
    );
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.len() == 4 && args[1] == "diff" {
        return diff(&args[2], &args[3]);
    }
    let mut text = String::new();
    std::io::stdin().read_to_string(&mut text).unwrap_or_else(|e| fail(format!("stdin: {e}")));
    println!("{}", solve(&text));
}

fn solve(text: &str) -> Value {
    let sp: Spot = serde_json::from_str(text).unwrap_or_else(|e| fail(format!("spot: {e}")));
    let t0 = Instant::now();
    let n = sp.players.len();
    if !(2..=MAXP).contains(&n) {
        fail(format!("players: 2 to {MAXP}"));
    }
    if !(3..=5).contains(&sp.board.len()) {
        fail("board: 3 cards (start on the flop), 4 (the turn) or 5 (the river)".into());
    }
    let board: Vec<Card> = sp.board.iter().map(|s| card_from_str(s).unwrap_or_else(|e| fail(format!("board: {e}")))).collect();
    if (1..board.len()).any(|i| board[..i].contains(&board[i])) {
        fail("board: the same card twice".into());
    }
    let first = board.len() - 3; // the street the solve starts on: 0 flop, 1 turn, 2 river
    let ranges: Vec<Vec<(Card, Card, f32)>> = sp.players.iter().map(|p| range_of(&p.range, &p.pos, &board)).collect();
    if !can_deal(&ranges, 0, 0) {
        fail("ranges: no way to give every player a hand without two of them holding the same card".into());
    }
    let stacks: Vec<i32> = sp.players.iter().map(|p| p.stack.or(sp.stack).unwrap_or_else(|| fail(format!("{}: no stack (give \"stack\" for all or per player)", p.pos)))).collect();
    if sp.pot <= 0 || stacks.iter().any(|&s| s <= 0) {
        fail("pot and stacks must be above zero".into());
    }

    let (bet, raise) = (sp.bet.as_deref().unwrap_or("33%,75%"), sp.raise.as_deref().unwrap_or("3x"));
    let street = |k: &str| -> (Vec<Size>, Vec<Size>) {
        let (b, r) = match sp.sizes.as_ref().and_then(|m| m.get(k)).and_then(|v| v.as_array()) {
            Some(a) if a.len() == 2 => (a[0].as_str().unwrap_or(""), a[1].as_str().unwrap_or("")),
            Some(_) => fail(format!("sizes for the {k}: [bets, raises]")),
            None => (bet, raise),
        };
        (parse_sizes(b).unwrap_or_else(|e| fail(format!("sizes for the {k}: {e}"))), parse_sizes(r).unwrap_or_else(|e| fail(format!("sizes for the {k}: {e}"))))
    };
    let (f, t, r) = (street("flop"), street("turn"), street("river"));
    let cfg = Config { n, pot: sp.pot, bets: [f.0, t.0, r.0], raises: [f.1, t.1, r.1], raise_cap: sp.raise_cap.unwrap_or(1), allin_thr: sp.allin_threshold.unwrap_or(1.5) };
    let (tb, rb) = (sp.turn_buckets.unwrap_or(30), sp.river_buckets.unwrap_or(30));
    if !(1..=255).contains(&tb) || !(1..=255).contains(&rb) {
        fail("turn_buckets and river_buckets: 1 to 255".into());
    }

    if sp.river_exact && first != 1 {
        fail("river_exact: only for a turn start (a board of 4 cards). A flop start would need a row per hand per turn and river card; a river start is exact already".into());
    }
    let live = 52 - board.len() as u64; // the cards that can still come

    // size first, without building anything. The starting street has a row per hand, later streets a row per bucket.
    let start = cfg.start(&stacks, first as u8);
    let c = count(&cfg, &start, &mut HashMap::new());
    let street_cells = |st: usize| -> u64 {
        if st == first {
            (0..n).map(|p| c.act[st][p] * ranges[p].len() as u64).sum()
        } else if sp.river_exact {
            (0..n).map(|p| c.act[st][p] * ranges[p].len() as u64 * live).sum()
        } else {
            c.street_acts(st) * [0, tb, rb][st] as u64
        }
    };
    let cells: u64 = (0..3).map(street_cells).sum();
    let decisions: u64 = c.dec.iter().sum();
    let bytes = cells * 8 + decisions * 16 + c.edges() * 12;
    let gb = |x: u64| x as f64 / (1u64 << 30) as f64;
    let tree_json = json!({ "decisions": { "flop": c.dec[0], "turn": c.dec[1], "river": c.dec[2] }, "endings": c.term,
        "table_cells": { "flop": street_cells(0), "turn": street_cells(1), "river": street_cells(2) },
        "gb_tables": (gb(cells * 8) * 1000.0).round() / 1000.0, "gb_tree": (gb(decisions * 16 + c.edges() * 12) * 1000.0).round() / 1000.0 });
    let combos: Vec<usize> = ranges.iter().map(|r| r.len()).collect();
    if sp.dry {
        return json!({ "ok": true, "dry": true, "players": n, "combos": combos, "tree": tree_json, "gb": (gb(bytes) * 1000.0).round() / 1000.0 });
    }
    let cap = sp.max_gb.unwrap_or(12.0);
    if gb(bytes) > cap {
        fail(format!("too big: {:.1} GB (limit {:.1}); fewer sizes, a lower raise_cap or fewer buckets", gb(bytes), cap));
    }
    if decisions > u32::MAX as u64 / 2 {
        fail("too big: more than two billion decisions".into());
    }

    let tree = Tree::build(&cfg, &start);
    let sv = Solver::new(n, sp.pot, &board, tree, ranges, tb, rb, sp.linear.unwrap_or(true), sp.avg_paths.unwrap_or(1), sp.river_exact);
    let setup_ms = t0.elapsed().as_millis() as u64;
    let threads = sp.threads.unwrap_or(1).max(1);
    let t1 = Instant::now();
    let st = sv.run(threads, sp.seed.unwrap_or(1), sp.max_iter.unwrap_or(u64::MAX), sp.max_ms.unwrap_or(10_000));
    let secs = t1.elapsed().as_secs_f64();

    let g = Game { cfg: &cfg, sv: &sv, pos: sp.players.iter().map(|p| p.pos.clone()).collect() };
    let ev: Vec<f64> = (0..n).map(|p| (st.ev[p] / st.ev_w.max(1.0) * 10.0).round() / 10.0).collect();
    let mut out = json!({ "ok": true, "players": n, "combos": combos, "iters": st.iters, "threads": threads, "setup_ms": setup_ms, "ms": (secs * 1000.0) as u64,
        "iters_per_sec": (st.iters as f64 / secs.max(1e-9)).round(), "us_per_iter_per_thread": r3(secs * 1e6 * threads as f64 / st.iters.max(1) as f64),
        "visits_per_iter": r3(st.visits as f64 / st.iters.max(1) as f64),
        "gb": (gb(sv.table_bytes() + sv.aux_bytes()) * 1000.0).round() / 1000.0, "tree": tree_json,
        "ev": ev, "ev_sum": (ev.iter().sum::<f64>() * 10.0).round() / 10.0, "pot": sp.pot,
        "abstraction": { "turn_buckets": tb, "river_buckets": rb, "raise_cap": cfg.raise_cap, "linear": sv.linear, "avg_paths": sv.avg_paths } });
    if sp.river_exact {
        // only when asked for, so that every other spot prints exactly what it always did
        out["abstraction"]["river_exact"] = json!(true);
    }
    if first > 0 {
        // only on a later-street start, so that a flop start prints exactly what it always did
        out["start"] = json!(["flop", "turn", "river"][first]);
    }

    let card_at = |i: usize| board.get(i).copied().unwrap_or(255);
    let mut wk = Walker { state: start, node: ROOT, due: false, over: false, turn: card_at(3), river: card_at(4), w: sv.hands.iter().map(|hs| hs.iter().map(|h| h.w).collect()).collect() };
    for tok in &sp.history {
        if tok.is_empty() {
            fail("history: an empty action".into());
        }
        if wk.over {
            fail(format!("history: the hand is over before {tok}"));
        }
        if wk.due {
            if !tok.starts_with('d') {
                fail(format!("history: a card is due before {tok} (write d7s)"));
            }
            let c = card_from_str(&tok[1..]).unwrap_or_else(|e| fail(format!("history {tok}: {e}")));
            g.deal(&mut wk, c).unwrap_or_else(|e| fail(format!("history {tok}: {e}")));
        } else {
            let i = pick(&g.labels(&wk), tok).unwrap_or_else(|e| fail(format!("history: {e}")));
            g.play(&mut wk, i);
        }
    }
    if sp.dump {
        if wk.state.street as usize != first || wk.due {
            fail("dump: only from a decision of the street the solve starts on".into());
        }
        let mut nodes = Map::new();
        g.dump(&wk, &mut Vec::new(), &mut nodes);
        out["nodes"] = Value::Object(nodes);
    } else if wk.over || wk.due {
        out["node"] = json!({ "ends": true, "bets": g.bets(&wk) });
        g.all_weights(&wk, &mut out);
    } else {
        out["node"] = g.node(&wk, sp.hand.as_deref(), false);
        if sp.ranges {
            g.all_weights(&wk, &mut out);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn nodes(v: &Value) -> &Map<String, Value> {
        v["nodes"].as_object().expect("a dump")
    }
    fn f(v: &Value) -> f64 {
        v.as_f64().expect("a number")
    }

    // The river, two players, pot 100, one bet size of 100 (the pot), no raise. BET holds the nuts (a set of kings)
    // or nothing (queen high), one combo each; CATCH holds aces, which beat the queen and lose to the set.
    // Known answer: the caller must make the bluff worth nothing, so it calls pot / (pot + bet) = 1/2; the bettor
    // must make the call worth nothing, so bluffs are bet / (pot + 2 bet) = 1/3 of its bets: the set always bets
    // and the queen bets half the time (0.5 against 1 = one in three). BET's value is then 1.5 pots with the set and
    // nothing with the queen = 75 on average, and CATCH's is 25. After a check CATCH gains nothing by betting.
    //
    // Tolerance: one thread and a fixed seed repeat exactly, so this cannot flicker. At 100,000 iterations the
    // seeds that were tried (1, 2, 3, at 50,000 and 200,000) were all within 0.02 of the answer; 0.03 leaves room.
    #[test]
    fn river_start_nuts_or_air_against_a_bluff_catcher() {
        let out = solve(
            r#"{"board":["2c","3d","7h","9s","Kc"],
                "players":[{"pos":"BET","range":{"KdKh":1,"QdJd":1}},{"pos":"CATCH","range":"AhAs"}],
                "pot":100,"stack":1000,"sizes":{"river":["100%",""]},"raise_cap":0,"allin_threshold":0,
                "max_iter":100000,"max_ms":600000,"seed":1,"threads":1,"dump":true}"#,
        );
        assert_eq!(out["start"], "river");
        assert_eq!(out["tree"]["decisions"], json!({"flop": 0, "turn": 0, "river": 4}));
        let n = nodes(&out);
        assert_eq!(n[""]["actions"], json!(["x", "b100"]));
        assert_eq!(n["b100"]["actions"], json!(["f", "c"]));
        let (tol, near) = (0.03, |x: &Value, want: f64| (f(x) - want).abs());
        assert!(near(&n[""]["strategy"]["KhKd"][1], 1.0) < tol, "the nuts bet {}", n[""]["strategy"]["KhKd"][1]);
        assert!(near(&n[""]["strategy"]["QdJd"][1], 0.5) < tol, "air bets {}", n[""]["strategy"]["QdJd"][1]);
        assert!(near(&n[""]["freq"][1], 0.75) < tol, "the range bets {}", n[""]["freq"][1]);
        assert!(near(&n["b100"]["freq"][1], 0.5) < tol, "the bluff catcher calls {}", n["b100"]["freq"][1]);
        // the bluffs' share of the bets, from the range that reaches the call or fold decision
        let r = &n["b100.c"]["ranges"]["BET"];
        let bluffs = f(&r["QdJd"]) / (f(&r["QdJd"]) + f(&r["KhKd"]));
        assert!((bluffs - 1.0 / 3.0).abs() < tol, "bluffs are {bluffs} of the bets");
        // values in chips: within 2 of 75 and 25 (2% of the pot)
        assert!(near(&out["ev"][0], 75.0) < 2.0 && near(&out["ev"][1], 25.0) < 2.0, "values {}", out["ev"]);
    }

    /// a combo with weight 0, and one that holds a board card, are in no decision of the dump
    #[test]
    fn weight_zero_and_board_combos_are_dropped() {
        let out = solve(
            r#"{"board":["2c","3d","7h","9s","Kc"],
                "players":[{"pos":"BET","range":{"KdKh":1,"QdJd":0.5,"JdTd":0,"KcQc":1,"6s6h":0.0}},{"pos":"CATCH","range":{"AhAs":1,"8c8d":0}}],
                "pot":100,"stack":1000,"sizes":{"river":["100%",""]},"raise_cap":0,"allin_threshold":0,
                "max_iter":2000,"max_ms":600000,"seed":1,"threads":1,"dump":true}"#,
        );
        assert_eq!(out["combos"], json!([2, 1]));
        let text = out.to_string();
        for gone in ["JdTd", "KcQc", "6s6h", "8d8c", "8c8d"] {
            assert!(!text.contains(gone), "{gone} should not be anywhere in the output");
        }
        assert_eq!(nodes(&out)[""]["weights"], json!({"KhKd": 1.0, "QdJd": 0.5}));
    }

    // A flop is solved (three players), the ranges it leaves after everybody checks are fed back unchanged as the
    // three ranges of a turn start, and the turn is solved with two seeds.
    // Tolerance: the two runs repeat exactly (one thread, fixed seeds), so this cannot flicker. At 400,000
    // iterations the 17 decisions reached at least 1% of the time differ by at most 0.029 in any action share and the
    // reach-weighted mean gap is 0.012; the limits are 0.05 and 0.02. Decisions almost never reached are not held
    // to a limit: the largest gap over all 54 is 0.19, at one whose acting range is nearly empty.
    #[test]
    fn turn_start_three_players_from_a_flop_dump_two_seeds_agree() {
        let mut flop: Value = serde_json::from_str(include_str!("../spots/tiny3.json")).unwrap();
        flop["max_iter"] = json!(30000);
        let fl = solve(&flop.to_string());
        let left = &nodes(&fl)["x.x.x"]["ranges"]; // where the flop ends after three checks: {"SB": {"KhKd": 0.61, ...}, ...}
        let turn = |seed: u64| {
            solve(
                &json!({"board": ["Ks", "7d", "2c", "9h"],
                    "players": [{"pos": "SB", "range": left["SB"]}, {"pos": "BB", "range": left["BB"]}, {"pos": "BTN", "range": left["BTN"]}],
                    "pot": 300, "stack": 900, "bet": "75%", "raise": "3x", "raise_cap": 1, "river_buckets": 12,
                    "max_iter": 400000, "max_ms": 600000, "seed": seed, "threads": 1, "dump": true})
                .to_string(),
            )
        };
        let (a, b) = (turn(1), turn(2));
        assert_eq!(a["start"], "turn");
        assert_eq!(a["tree"]["decisions"]["flop"], 0);
        assert_eq!(a["tree"]["table_cells"]["flop"], 0);
        // the weights came back as they went in: the first decision's weights are the range that was fed, less the
        // hands that hold the turn card
        let (fed, back) = (left["SB"].as_object().unwrap(), nodes(&a)[""]["weights"].as_object().unwrap());
        let live: Vec<&String> = fed.keys().filter(|k| !k.contains("9h")).collect();
        assert!(live.len() < fed.len(), "the turn card should remove some hands");
        assert_eq!(back.len(), live.len());
        for k in live {
            assert_eq!(f(&back[k]) as f32, f(&fed[k]) as f32, "weight of {k}");
        }
        // every key of the dump is a turn decision or the place the turn ends
        assert!(nodes(&a).iter().all(|(k, v)| v["ends"] == true || (v["strategy"].is_object() && !k.contains('d'))));
        let (all, reached, mean, n, n1) = freq_gaps(nodes(&a), nodes(&b));
        println!("turn start, 3 players, seeds 1 and 2: {n} decisions, largest gap {all:.3}; {n1} reached 1%+, largest gap {reached:.3}; reach-weighted mean {mean:.3}");
        assert!(n >= 10 && n1 >= 3);
        assert!(reached < 0.05, "decisions reached 1%+ of the time differ by {reached}");
        assert!(mean < 0.02, "reach-weighted mean gap {mean}");
    }

    /// a turn start without river_exact prints what the code before that option printed: spots/turn-golden.out.json
    /// was written by that binary (one thread, seed 5, 20,000 iterations). With the option on, the same spot runs,
    /// has a river row per hand per river card (48 cards left), and its dump holds turn decisions only.
    #[test]
    fn turn_start_river_exact_runs_and_off_is_unchanged() {
        let strip = |mut v: Value| {
            for k in ["setup_ms", "ms", "iters_per_sec", "us_per_iter_per_thread"] {
                assert!(v.as_object_mut().unwrap().remove(k).is_some(), "{k} missing");
            }
            v.to_string()
        };
        let spot = include_str!("../spots/turn-golden.json");
        let old: Value = serde_json::from_str(include_str!("../spots/turn-golden.out.json")).unwrap();
        let off: Value = serde_json::from_str(&solve(spot).to_string()).unwrap();
        assert!(strip(old) == strip(off.clone()), "a turn start no longer gives the output it gave before");

        let mut sp: Value = serde_json::from_str(spot).unwrap();
        sp["river_exact"] = json!(true);
        let on = solve(&sp.to_string());
        assert_eq!(on["start"], "turn");
        assert_eq!(on["abstraction"]["river_exact"], true);
        assert_eq!(on["iters"], 20000);
        // the same tree; the turn tables are the same size and the river tables are rows per hand per river card
        assert_eq!(on["tree"]["decisions"], off["tree"]["decisions"]);
        assert_eq!(on["tree"]["table_cells"]["turn"], off["tree"]["table_cells"]["turn"]);
        let (cells_on, cells_off) = (f(&on["tree"]["table_cells"]["river"]), f(&off["tree"]["table_cells"]["river"]));
        // 12 buckets against 48 river cards times 23 to 33 hands
        assert!(cells_on > cells_off * 48.0 * 23.0 / 12.0 && cells_on < cells_off * 48.0 * 33.0 / 12.0, "river cells {cells_on} against {cells_off}");
        // the dump: the same turn decisions as with buckets, every hand's shares add up to one, the values add up to the pot
        let (a, b) = (nodes(&on), nodes(&off));
        assert!(a.len() == b.len() && a.keys().all(|k| b.contains_key(k)));
        assert!(a.iter().all(|(k, v)| v["ends"] == true || (v["strategy"].is_object() && !k.contains('d'))));
        assert_eq!(a[""]["actions"], json!(["x", "b225"]));
        assert_eq!(a[""]["weights"], b[""]["weights"]);
        for (hand, row) in a[""]["strategy"].as_object().unwrap() {
            let sum: f64 = row.as_array().unwrap().iter().map(f).sum();
            assert!((sum - 1.0).abs() < 0.005, "{hand}: shares add up to {sum}");
        }
        assert!((f(&on["ev_sum"]) - 300.0).abs() < 15.0, "values {} do not add up to the pot", on["ev"]);
        // the river is reached and played from exact rows: a river decision after check, check, check and a card
        sp["history"] = json!(["x", "x", "x", "d3s"]);
        sp["dump"] = json!(false);
        sp["hand"] = json!("KhKd");
        let rv = solve(&sp.to_string());
        assert_eq!(rv["node"]["hand"]["visited"], true, "{}", rv["node"]);
    }

    #[test]
    #[should_panic(expected = "river_exact: only for a turn start")]
    fn river_exact_is_refused_on_a_flop_start() {
        let mut sp: Value = serde_json::from_str(include_str!("../spots/tiny3.json")).unwrap();
        sp["river_exact"] = json!(true);
        solve(&sp.to_string());
    }

    /// a flop start prints what the code before later-street starts printed: spots/flop-golden.out.json was written
    /// by that binary (one thread, seed 5, 20,000 iterations). The four timing fields are left out of the comparison.
    #[test]
    fn flop_start_is_unchanged() {
        let strip = |mut v: Value| {
            for k in ["setup_ms", "ms", "iters_per_sec", "us_per_iter_per_thread"] {
                assert!(v.as_object_mut().unwrap().remove(k).is_some(), "{k} missing");
            }
            v.to_string()
        };
        let old: Value = serde_json::from_str(include_str!("../spots/flop-golden.out.json")).unwrap();
        // the new output goes through text as well, so both sides are read by the same number parser
        let new: Value = serde_json::from_str(&solve(include_str!("../spots/flop-golden.json")).to_string()).unwrap();
        assert!(strip(old) == strip(new), "a flop start no longer gives the output it gave before");
    }
}
