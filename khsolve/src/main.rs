// khsolve: one heads-up postflop spot in (JSON on stdin), its solved strategy out (JSON on stdout).
// The solving is b-inary's postflop-solver (AGPL-3.0, discounted CFR). This file only reads a spot, walks to the node
// asked for and prints what the solver plays there.
//
//   echo '{"board":["Td","9d","6h","Qc"],"oop":"66+,AJs+","ip":"QQ-22,AQs-A2s","pot":200,"stack":900,
//          "history":["x","b120"],"hand":"9s9h"}' | khsolve
//
// board    3, 4 or 5 cards: the street the tree starts on
// oop, ip  each a range string ("66+,A8s+") or {"AhKd": 0.5, ...}: the ranges AT THE START of that street
// pot, stack  whole numbers, same unit (the caller uses hundredths of a big blind)
// history  what happened since: x check, c call, f fold, b<total> or r<total> (the nearest size in the tree), a all in,
//          d<card> a dealt card ("d7s"); the answer is for the node this ends on
// hand     the cards to answer for (the player to act at that node)
// bet, raise  sizes for every street, default "33%,75%" and "3x" (the solver adds an all-in when the stack is short)
// sizes    per street instead: {"flop":["33%,75%","3x"],"turn":["66%","a"],"river":["66%","a"]}; a street left out uses
//          bet/raise. A flop solve is only kept for its flop strategy (the turn and river are solved again live), so its
//          later streets can be coarse: that is what makes a flop fit in memory.
// max_ms, max_iter, target  stop at the first reached: milliseconds, iterations, exploitability as a share of the pot
// dump     true: every decision of the first street with its strategy, and both ranges where the street ends
use postflop_solver::*;
use serde::Deserialize;
use serde_json::{json, Map, Value};
use std::io::Read;
use std::time::Instant;

#[derive(Deserialize)]
struct Spot {
    board: Vec<String>,
    oop: Value,
    ip: Value,
    pot: i32,
    stack: i32,
    #[serde(default)]
    history: Vec<String>,
    hand: Option<String>,
    bet: Option<String>,
    raise: Option<String>,
    sizes: Option<Map<String, Value>>,
    max_ms: Option<u64>,
    max_iter: Option<u32>,
    target: Option<f32>,
    rake: Option<f64>,
    rake_cap: Option<f64>,
    max_gb: Option<f64>,
    #[serde(default)]
    dump: bool,
    #[serde(default)]
    ranges: bool,
}

fn fail(msg: String) -> ! {
    println!("{}", json!({ "ok": false, "error": msg }));
    std::process::exit(0)
}

fn two(s: &str) -> Result<(Card, Card), String> {
    if s.len() != 4 {
        return Err(format!("hand {s}: want four characters like AhKd"));
    }
    Ok((card_from_str(&s[0..2])?, card_from_str(&s[2..4])?))
}

fn range_of(v: &Value, who: &str) -> Range {
    match v {
        Value::String(s) => s.parse::<Range>().unwrap_or_else(|e| fail(format!("{who} range: {e}"))),
        Value::Object(m) => {
            let mut r = Range::new();
            for (k, w) in m {
                let (a, b) = two(k).unwrap_or_else(|e| fail(format!("{who} range: {e}")));
                r.set_weight_by_cards(a, b, w.as_f64().unwrap_or(0.0).clamp(0.0, 1.0) as f32);
            }
            r
        }
        _ => fail(format!("{who} range: a string or an object")),
    }
}

fn name(a: &Action) -> String {
    match a {
        Action::Fold => "f".into(),
        Action::Check => "x".into(),
        Action::Call => "c".into(),
        Action::Bet(n) => format!("b{n}"),
        Action::Raise(n) => format!("r{n}"),
        Action::AllIn(n) => format!("a{n}"),
        Action::Chance(c) => format!("d{}", card_to_string(*c).unwrap_or_default()),
        _ => "?".into(),
    }
}

/// the index of the tree's action that a played action means: the same kind, and for a bet the nearest size
fn pick(actions: &[Action], tok: &str) -> Result<usize, String> {
    let find = |f: &dyn Fn(&Action) -> bool| actions.iter().position(|a| f(a));
    let hit = match &tok[..1] {
        "x" => find(&|a| matches!(a, Action::Check)),
        "c" => find(&|a| matches!(a, Action::Call)),
        "f" => find(&|a| matches!(a, Action::Fold)),
        "a" if tok.len() == 1 => find(&|a| matches!(a, Action::AllIn(_))),
        "b" | "r" | "a" => {
            let want: f64 = tok[1..].parse().map_err(|_| format!("action {tok}: no amount"))?;
            let mut best: Option<(usize, f64)> = None;
            for (i, a) in actions.iter().enumerate() {
                if let Action::Bet(n) | Action::Raise(n) | Action::AllIn(n) = a {
                    // sizes are compared as ratios: 60 against 33 and 75 is nearer 75
                    let d = ((*n as f64).max(1.0) / want.max(1.0)).ln().abs();
                    if best.map_or(true, |(_, bd)| d < bd) {
                        best = Some((i, d));
                    }
                }
            }
            best.map(|(i, _)| i)
        }
        _ => None,
    };
    hit.ok_or_else(|| format!("action {tok} is not possible here: {:?}", actions.iter().map(name).collect::<Vec<_>>()))
}

fn weights_of(game: &PostFlopGame, p: usize) -> Value {
    let hands = holes_to_strings(game.private_cards(p)).unwrap_or_default();
    let w = game.weights(p);
    let mut m = Map::new();
    for (h, x) in hands.iter().zip(w.iter()) {
        if *x >= 0.0005 {
            m.insert(h.clone(), json!((*x as f64 * 1000.0).round() / 1000.0));
        }
    }
    Value::Object(m)
}

/// what the solver plays at the current node: the actions, each action's share of the whole range, and per hand
fn node(game: &mut PostFlopGame, hand: Option<&str>, all: bool) -> Value {
    game.cache_normalized_weights();
    let p = game.current_player();
    let actions = game.available_actions();
    let hands = holes_to_strings(game.private_cards(p)).unwrap_or_default();
    let n = hands.len();
    let s = game.strategy();
    let w = game.normalized_weights(p).to_vec();
    let tot: f32 = w.iter().sum();
    let freq: Vec<f64> = (0..actions.len())
        .map(|a| if tot > 0.0 { (0..n).map(|h| s[a * n + h] * w[h]).sum::<f32>() as f64 / tot as f64 } else { 0.0 })
        .map(|x| (x * 1000.0).round() / 1000.0)
        .collect();
    let mut out = json!({ "player": if p == 0 { "oop" } else { "ip" }, "actions": actions.iter().map(name).collect::<Vec<_>>(), "freq": freq,
                          "bets": game.total_bet_amount() });
    let row = |h: usize| -> Vec<f64> { (0..actions.len()).map(|a| (s[a * n + h] as f64 * 1000.0).round() / 1000.0).collect() };
    if let Some(hs) = hand {
        // either order of the two cards
        let rev = if hs.len() == 4 { format!("{}{}", &hs[2..4], &hs[0..2]) } else { String::new() };
        match hands.iter().position(|x| x == hs || *x == rev) {
            Some(i) => {
                let ev = game.expected_values(p);
                let eq = game.equity(p);
                out["hand"] = json!({ "cards": hands[i], "strategy": row(i), "ev": ev[i], "equity": eq[i], "weight": game.weights(p)[i] });
            }
            None => out["hand"] = json!({ "cards": hs, "error": "not in this player's range here" }),
        }
    }
    if all {
        let mut m = Map::new();
        for (i, h) in hands.iter().enumerate() {
            if w[i] > 0.0 {
                m.insert(h.clone(), json!(row(i)));
            }
        }
        out["strategy"] = Value::Object(m);
    }
    out
}

/// every decision of the starting street, depth first; where the street ends (a card is due) both ranges as they stand
fn dump(game: &mut PostFlopGame, hist: &mut Vec<usize>, path: &mut Vec<String>, nodes: &mut Map<String, Value>) {
    game.apply_history(hist);
    let key = path.join(".");
    if game.is_terminal_node() {
        return;
    }
    if game.is_chance_node() {
        nodes.insert(key, json!({ "ends": true, "bets": game.total_bet_amount(), "oop": weights_of(game, 0), "ip": weights_of(game, 1) }));
        return;
    }
    let v = node(game, None, true);
    let acts: Vec<String> = v["actions"].as_array().unwrap().iter().map(|a| a.as_str().unwrap().to_string()).collect();
    nodes.insert(key, v);
    for (i, a) in acts.iter().enumerate() {
        hist.push(i);
        path.push(a.clone());
        dump(game, hist, path, nodes);
        hist.pop();
        path.pop();
    }
}

fn main() {
    let mut text = String::new();
    std::io::stdin().read_to_string(&mut text).unwrap_or_else(|e| fail(format!("stdin: {e}")));
    let sp: Spot = serde_json::from_str(&text).unwrap_or_else(|e| fail(format!("spot: {e}")));
    let t0 = Instant::now();
    let b = &sp.board;
    if b.len() < 3 || b.len() > 5 {
        fail("board: 3, 4 or 5 cards".into());
    }
    let card = |s: &String| card_from_str(s).unwrap_or_else(|e| fail(format!("board: {e}")));
    let card_config = CardConfig {
        range: [range_of(&sp.oop, "oop"), range_of(&sp.ip, "ip")],
        flop: flop_from_str(&b[..3].concat()).unwrap_or_else(|e| fail(format!("board: {e}"))),
        turn: if b.len() > 3 { card(&b[3]) } else { NOT_DEALT },
        river: if b.len() > 4 { card(&b[4]) } else { NOT_DEALT },
    };
    let sizes = BetSizeOptions::try_from((sp.bet.as_deref().unwrap_or("33%,75%"), sp.raise.as_deref().unwrap_or("3x")))
        .unwrap_or_else(|e| fail(format!("sizes: {e}")));
    let street = |k: &str| -> BetSizeOptions {
        match sp.sizes.as_ref().and_then(|m| m.get(k)).and_then(|v| v.as_array()) {
            Some(a) if a.len() == 2 => BetSizeOptions::try_from((a[0].as_str().unwrap_or(""), a[1].as_str().unwrap_or("")))
                .unwrap_or_else(|e| fail(format!("sizes for the {k}: {e}"))),
            Some(_) => fail(format!("sizes for the {k}: [bets, raises]")),
            None => sizes.clone(),
        }
    };
    let (fs, ts, rs) = (street("flop"), street("turn"), street("river"));
    let tree_config = TreeConfig {
        initial_state: match b.len() { 3 => BoardState::Flop, 4 => BoardState::Turn, _ => BoardState::River },
        starting_pot: sp.pot,
        effective_stack: sp.stack,
        rake_rate: sp.rake.unwrap_or(0.0),
        rake_cap: sp.rake_cap.unwrap_or(0.0),
        flop_bet_sizes: [fs.clone(), fs],
        turn_bet_sizes: [ts.clone(), ts],
        river_bet_sizes: [rs.clone(), rs],
        turn_donk_sizes: None,
        river_donk_sizes: None,
        add_allin_threshold: 1.5,
        force_allin_threshold: 0.15,
        merging_threshold: 0.1,
    };
    let tree = ActionTree::new(tree_config).unwrap_or_else(|e| fail(format!("tree: {e}")));
    let mut game = PostFlopGame::with_config(card_config, tree).unwrap_or_else(|e| fail(format!("game: {e}")));
    let (mem, mem_small) = game.memory_usage();
    let gb = |x: u64| x as f64 / (1u64 << 30) as f64;
    let cap = sp.max_gb.unwrap_or(8.0);
    if gb(mem_small) > cap {
        fail(format!("too big: {:.1} GB even compressed (limit {:.1})", gb(mem_small), cap));
    }
    let compress = gb(mem) > cap;
    game.allocate_memory(compress);

    let target = sp.target.unwrap_or(0.005) * sp.pot as f32;
    let (max_iter, max_ms) = (sp.max_iter.unwrap_or(1000), sp.max_ms.unwrap_or(10_000) as u128);
    let mut expl = compute_exploitability(&game);
    let mut it = 0u32;
    while it < max_iter && expl > target && t0.elapsed().as_millis() < max_ms {
        solve_step(&game, it);
        it += 1;
        if it % 10 == 0 {
            expl = compute_exploitability(&game);
        }
    }
    finalize(&mut game);
    let expl = compute_exploitability(&game);
    let solve_ms = t0.elapsed().as_millis() as u64;

    let mut out = json!({ "ok": true, "iters": it, "ms": solve_ms, "exploit_pct_pot": (expl as f64 / sp.pot as f64 * 10000.0).round() / 100.0,
                          "gb": (gb(if compress { mem_small } else { mem }) * 100.0).round() / 100.0, "compressed": compress });
    for tok in &sp.history {
        if game.is_terminal_node() {
            fail(format!("history: the hand is over before {tok}"));
        }
        if game.is_chance_node() {
            if !tok.starts_with('d') {
                fail(format!("history: a card is due before {tok} (write d7s)"));
            }
            let c = card_from_str(&tok[1..]).unwrap_or_else(|e| fail(format!("history {tok}: {e}")));
            if game.possible_cards() & (1u64 << c) == 0 {
                fail(format!("history {tok}: that card is not in the deck here"));
            }
            game.play(c as usize);
        } else {
            let i = pick(&game.available_actions(), tok).unwrap_or_else(|e| fail(format!("history: {e}")));
            game.play(i);
        }
    }
    if sp.dump {
        let mut nodes = Map::new();
        let mut hist: Vec<usize> = game.history().to_vec();
        dump(&mut game, &mut hist, &mut Vec::new(), &mut nodes);
        out["nodes"] = Value::Object(nodes);
    } else if game.is_terminal_node() || game.is_chance_node() {
        out["node"] = json!({ "ends": true, "bets": game.total_bet_amount() });
        out["oop"] = weights_of(&game, 0);
        out["ip"] = weights_of(&game, 1);
    } else {
        out["node"] = node(&mut game, sp.hand.as_deref(), false);
        if sp.ranges {
            out["oop"] = weights_of(&game, 0);
            out["ip"] = weights_of(&game, 1);
        }
    }
    println!("{}", out);
}
