# multiway

A feasibility prototype: a no-limit hold'em **flop** solver for 2 to 6 players, written from scratch (no solver
library). One spot in as JSON on stdin, a strategy out as JSON on stdout, close to the heads-up `khsolve` tool.

With three or more players there is no guarantee that this method reaches an equilibrium. This tool does not measure
how far from one it is (see "Not verified").

    cargo build --release
    target/release/multiway < spots/tiny3.json > a.json
    target/release/multiway diff a.json b.json      # two dumps of one spot (e.g. two seeds): how far apart

## Method

External-sampling Monte Carlo CFR. One iteration = for each player in turn: deal every player a hand from their
range, deal a turn and a river, then walk the betting tree trying every action at that player's decisions and one
sampled action at everybody else's. Regrets and average weights are linear-weighted by iteration number by default.

The average strategy is collected on separate walks (`avg_paths` per player per iteration) in which the player follows
the current strategy and the others act uniformly at random. That keeps the average weighted by the player's own play
only; the usual two-player shortcut (adding it along the regret walks) would also weight it by a third player's play.

Threads share the tables without locks, so some updates are lost. One thread with one seed repeats exactly.

## What is abstracted

| | |
|---|---|
| Start | The flop only (3 board cards). |
| Flop hands | Exact: one table row per combo. |
| Turn and river hands | Bucketed. River bucket = where the hand stands on the final board among every hand in any player's starting range (share it beats, ties half), cut into `river_buckets` equal slices. Turn bucket = the rank of its average river standing, cut into `turn_buckets` slices. Defaults 30 and 30, at most 255. |
| What a bucket forgets | The turn and river cards themselves (board texture), draws as such (a flush draw and a made hand of equal average strength share a turn bucket), and blockers. The betting history is remembered in full. |
| Bets | `bet`: shares of the pot, default `33%,75%`. |
| Raises | `raise`: `3x` (multiple of the bet faced) or `NN%` (of the pot after calling), default `3x`. |
| Raise cap | `raise_cap` raises per street after the opening bet, default 1. After that only fold or call. |
| All-in | Offered when the stack is at most `allin_threshold` pots (default 1.5), or by writing `a` as a size. A size that takes 80% or more of the stack becomes all-in. |
| Side pots | Computed from what each player put in. Per-player stacks are accepted. |
| Not modelled | Rake, minimum-raise rules beyond "at least double the bet", donk-bet restrictions. |

## JSON in

```json
{
  "board": ["Ks", "7d", "2c"],
  "players": [
    {"pos": "SB",  "range": "KK,77,AKs,KQs,QJs,T9s,A5s"},
    {"pos": "BB",  "range": "22,K7s,AKo,KJs,JTs,98s,A4s"},
    {"pos": "BTN", "range": {"AhAd": 1, "7s7h": 0.5}, "stack": 700}
  ],
  "pot": 300, "stack": 900,
  "max_iter": 300000, "max_ms": 20000, "seed": 1, "threads": 1,
  "dump": true
}
```

- `players`: in the order they act after the flop (first to act first). `pos` is only a label. `range` is a range
  string (`66+,AJs+,KQo,QQ-22,AQs-A2s,JTs-54s,T9s:0.5,AhKd`) or `{"AhKd": 0.5}`. `stack` per player overrides the
  shared `stack`.
- `pot`, `stack`: whole numbers in one unit, as in khsolve.
- `bet`, `raise`, and `sizes` per street (`{"turn": ["66%", "a"], "river": ["66%", "a"]}` = [bets, raises]), as in khsolve.
- `raise_cap`, `allin_threshold`, `turn_buckets`, `river_buckets`: see the table.
- `max_iter`, `max_ms` (default 10000): stop at the first reached. `seed`, `threads` (default 1), `max_gb` (default 12).
- `linear` (default true), `avg_paths` (default 1).
- `history`, `hand`, `ranges`, `dump`: as in khsolve. History tokens: `x c f`, `b<total>` / `r<total>` / `a` (nearest
  size in the tree; the total is the player's chips on this street), `d7s` for a dealt card.
- `dry: true`: only count the tree and the memory, solve nothing.

## JSON out

`ok`, `iters`, `ms`, `iters_per_sec`, `us_per_iter_per_thread`, `visits_per_iter`, `gb`, `tree` (decisions per
street, table cells), `ev` (each player's average sampled value in chips; `ev_sum` should be close to `pot`), and:

- `node`: `player` (the `pos` label), `seat`, `actions`, `freq` (share of the range per action), `bets` (chips in per
  seat), and `hand` when asked (`strategy`, `weight`; no per-hand value or equity in this prototype).
- with `dump`: `nodes`, keyed by the action path (`""`, `"x"`, `"x.b99.c"`), every flop decision with `strategy` and
  `weights` per hand; where the flop ends, `ranges` per player.

## Measured (tiny runs on a laptop, one thread unless said)

`spots/tiny3.json`: 3 players, 24 / 29 / 33 combos, K72 rainbow, pot 300, stacks 900, 12 + 12 buckets.
Tree: 84 flop, 1,113 turn, 4,140 river decisions. Peak memory 5.4 MB.

| iterations | time | flop root, seed 1 vs 2 | all flop decisions, reach-weighted | root action shares, largest gap |
|---|---|---|---|---|
| 300,000 | 2.0 s | 0.179 | 0.180 | 0.048 |
| 1,200,000 | 8.1 s | 0.103 | 0.136 | 0.008 |

The difference is total variation per hand (half the summed absolute difference of its action probabilities; 0 = the
same, 1 = opposite), averaged over the range. Speed: 148,000 iterations a second, 6.7 microseconds each, about 168
tree visits per iteration. Player values at 1.2M: 161.3 / 60.7 / 78.3 against 161.3 / 60.1 / 78.0.

Control, the same spot with two players (where the method is proven to converge): root difference 0.260 at 300k and
0.183 at 1.2M. So the seed-to-seed spread is not worse with three players than with two; much of it is sampling noise
and hands that are close to indifferent. It is not evidence of equilibrium either way.

Sanity at 300k (facing a 75% pot bet, seed 1 / seed 2): bottom set 22 folds 0.1% / 1.2%; top two K7s never folds and
raises 33% / 13%; A4s (ace high) folds 100% / 100%; JTs folds 99% / 86%. First to act, QJs (no pair) checks 96% / 100%.

Wide ranges (333 combos each, pot 250 per player, stacks 9,750, default sizes on every street, 100 + 100 buckets),
one-second runs:

| players | flop / turn / river decisions | memory | microseconds per iteration |
|---|---|---|---|
| 3 | 63 / 1,998 / 23,439 | 0.05 GB | 14.6 |
| 4 | 308 / 21,228 / 200,652 | 0.39 GB | 27.9 |
| 5 | 1,305 / 192,515 / 1,559,915 | 2.9 GB | 60.0 |

Four threads on the 3-player spot: 276,700 iterations a second against 68,700 with one.

## Not verified

- Distance from equilibrium. There is no best-response calculation. Two seeds agreeing is not proof.
- Agreement with the heads-up solver on a two-player spot.
- Any run on a GitHub Actions runner: speeds above are from a laptop.
- Runs longer than 8 seconds or beyond 1.2M iterations; 4 and 5 players beyond one second (their strategies were
  not read); 6 players never run.
- What lost updates between threads do to the result (only speed was measured, for one second).
- Whether the buckets are good enough: turn and river strategies were not inspected.
- Side pots with unequal stacks: the code is there, every run used equal stacks.
- The hand ranker and range reader beyond their small unit tests (`cargo test`).
