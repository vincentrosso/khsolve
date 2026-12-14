# multiway

A feasibility prototype: a no-limit hold'em solver for 2 to 6 players, written from scratch (no solver library).
A spot starts on the **flop**, the **turn** or the **river**. One spot in as JSON on stdin, a strategy out as JSON on
stdout, close to the heads-up `khsolve` tool.

With three or more players there is no guarantee that this method reaches an equilibrium. This tool does not measure
how far from one it is (see "Not verified").

    cargo build --release
    target/release/multiway < spots/tiny3.json > a.json
    target/release/multiway diff a.json b.json      # two dumps of one spot (e.g. two seeds): how far apart

## Method

External-sampling Monte Carlo CFR. One iteration = for each player in turn: deal every player a hand from their
range, deal the cards still to come (turn and river, river only, or none), then walk the betting tree trying every action at that player's decisions and one
sampled action at everybody else's. Regrets and average weights are linear-weighted by iteration number by default.

The average strategy is collected on separate walks (`avg_paths` per player per iteration) in which the player follows
the current strategy and the others act uniformly at random. That keeps the average weighted by the player's own play
only; the usual two-player shortcut (adding it along the regret walks) would also weight it by a third player's play.

Threads share the tables without locks, so some updates are lost. One thread with one seed repeats exactly.

## What is abstracted

| | |
|---|---|
| Start | The flop (3 board cards), the turn (4) or the river (5). |
| Hands on the starting street | Exact: one table row per combo, whichever street that is. |
| Flop start: turn and river hands | Bucketed, as described in the next row. |
| Turn start: river hands | Bucketed into `river_buckets` slices on the real five-card board (`turn_buckets` is not used). With `"river_exact": true` they are exact instead: one row per combo for each of the 48 river cards, no buckets (`river_buckets` is then not used). That is about 150 times the river rows on wide ranges and it converges far more slowly: see "Exact river hands on a turn start" before using it. |
| River start | Nothing is bucketed and no card is dealt: every decision has a row per combo. |
| Buckets | River bucket = where the hand stands on the final board among every hand in any player's starting range (share it beats, ties half), cut into `river_buckets` equal slices. Turn bucket = the rank of its average river standing, cut into `turn_buckets` slices. Defaults 30 and 30, at most 255. |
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

- `board`: 3, 4 or 5 cards. The solve starts on the street the board is at: `["Ks","7d","2c","9h"]` starts on the
  turn. The output then has `"start": "turn"` (or `"river"`; a flop start prints no `start`).
- `players`: the players still in the hand, in the order they act after the flop (first to act first). Somebody
  who folded earlier is left out. `pos` is only a label. `stack` per player overrides the shared `stack`.
- `range`: a range string (`66+,AJs+,KQo,QQ-22,AQs-A2s,JTs-54s,T9s:0.5,AhKd`) or explicit weighted combos,
  `{"AhKd": 0.5, "7s7c": 1.0}`: four characters per combo, either card first, weight 0 to 1 (clamped). A combo with
  weight 0, or one that holds a board card, is dropped. Hands are dealt in proportion to their weights; a deal in
  which two players hold the same card is thrown away and dealt again.
- `pot`, `stack`: whole numbers in one unit, as in khsolve, as they stand at the START of the street being solved.
  Chips that went in on earlier streets are in `pot` and out of the stacks.
- `bet`, `raise`, and `sizes` per street (`{"turn": ["66%", "a"], "river": ["66%", "a"]}` = [bets, raises]), as in
  khsolve. A turn start uses the `turn` and `river` entries, a river start the `river` entry.
- `raise_cap`, `allin_threshold`, `turn_buckets`, `river_buckets`: see the table.
- `river_exact` (default false): turn start only (a board of 4 cards), exact river hands instead of buckets. Any other
  board is refused with an error. The output then has `"river_exact": true` under `abstraction`; without the option
  nothing in the output changes.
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
- with `dump`: `nodes`, keyed by the action path (`""`, `"x"`, `"x.b99.c"`), every decision of the starting street
  (flop, turn or river) with `strategy` and `weights` per hand; where that street ends, `ranges` per player.

### From one street to the next

Where a street ends in a dump (`"ends": true`), `nodes["<path>"].ranges["<pos>"]` is that player's range as it stands
there: an object of combo to weight. It goes into the next solve unchanged, as that player's `range`:

```json
{
  "board": ["Ks", "7d", "2c", "9h"],
  "players": [
    {"pos": "SB",  "range": {"KhKd": 0.61, "QsJs": 1.0}},
    {"pos": "BB",  "range": {"2h2d": 0.97, "AdKc": 0.4}},
    {"pos": "BTN", "range": {"AhAd": 0.12, "6c5c": 1.0}}
  ],
  "pot": 300, "stack": 900, "dump": true
}
```

Add the new card to `board`, leave out anybody who folded, and give `pot` and the stacks as they are after the
earlier betting (the end node's `bets` are the chips each seat put in). Hands that hold the new card are dropped by
the reader. The `weights` object of a decision has the same shape (the acting player's range on arriving there) and
can be fed the same way. Weights in `ranges` are rounded to three places, and a hand under 0.0005 is left out.
Without a dump, `ranges: true` after a `history` gives the same objects.

`multiway diff a.json b.json` compares the starting street's decisions whichever street that is (its `all_flop` and
`flop_decisions_compared` names are kept from the flop-only version). `freq` in its output is about action shares per
decision: the largest gap over every decision, over those reached at least 1% of the time, and the reach-weighted mean.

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

### Later-street starts (laptop, `threads: 2`)

Three players, the three ranges of the first line of `spots3/btn-sb-bb-100.jsonl`, pot 1000, stacks 13000, sizes
`66%` / `a` on the turn and river, 100 river buckets. River start on 4s 3h 2d Kc 9s (122 / 338 / 482 combos); turn
start on 4s 3h 2d Kc (129 / 358 / 510 combos). Two runs, seeds 1 and 2, compared with `multiway diff`. Gaps are in
points of an action's share of the range at a decision.

| start | decisions | iterations a second | peak memory | run | largest gap, decisions reached 1%+ | largest gap, all 33 decisions |
|---|---|---|---|---|---|---|
| river | 33 river | 730,000 | 7 MB | 5 s | 1.0 | 12.4 |
| | | | | 20 s | 0.8 | 7.6 |
| | | | | 60 s | 0.8 | 11.8 |
| | | | | 115 s | 0.8 | 6.6 |
| turn | 33 turn, 168 river | 500,000 | 8 MB | 5 s | 2.0 | 3.6 |
| | | | | 20 s | 1.6 | 5.1 |
| | | | | 60 s | 1.0 | 6.2 |
| | | | | 115 s | 1.3 | 2.1 |

The decisions that are reached at least 1% of the time (9 to 12 of the 33) agree within 2 points after 5 seconds.
Over all 33 decisions the two seeds do NOT come within 2 points in 115 seconds on either street. The decisions that
stay apart are reached less than once in 10,000 hands and the acting player's range there is close to empty (on this
river the first player bets 0.1% of the time, so its range after its own bet is a tenth of one combo); their shares
are a ratio of two very small numbers. Per-hand strategies differ more than the shares do (turn, 115 s: total
variation 0.018 at the first decision, range-weighted).

### Exact river hands on a turn start (`river_exact`, laptop, `threads: 2`)

The same three ranges, board Ks 7h 2d 9h (123 / 342 / 487 combos), pot 1000, stacks 13000, sizes `66%` / `a`:
33 turn and 168 river decisions. Bucketed = 100 river buckets. Gaps are in points of an action's share of the range
at a turn decision, over the decisions reached at least 1% of the time (12 to 14 of the 33), from `multiway diff`.

| | bucketed (100) | exact |
|---|---|---|
| river table cells | 38,400 | 5,849,088 |
| peak memory | 8 MB | 54 MB |
| iterations a second | 500,000 to 557,000 | 404,000 to 448,000 |
| seed 1 vs seed 2, largest gap: 5 s / 20 s / 100 s | 1.6 / 2.6 / 1.0 | 2.0 / 1.7 / 0.8 |
| against its own 100 s answer, largest gap: 5 s / 20 s | 3.9 / 2.0 | 26.4 / 14.7 |
| player values (pot 1000): 5 s | 354 / 288 / 359 | 496 / 261 / 245 |
| player values: 20 s | 349 / 288 / 363 | 386 / 291 / 321 |
| player values: 100 s | 350 / 287 / 364 | 358 / 289 / 353 |

Bucketed against exact, same seed: largest gap 27.7 points after 5 s each, 16.8 after 20 s, 7.9 after 100 s
(reach-weighted mean 8.5 / 6.4 / 2.9; the four seed pairings at 100 s give 7.6 to 8.3 and 2.9 to 3.2).

What this says:

- After 100 s the two answers are 8 points apart at the worst decision and 3 on average, against 1 point of
  seed-to-seed noise. So they do differ by more than the noise.
- That difference cannot be put down to bucketing. The exact run has not settled in 100 s: its answer still moves by
  15 points between 20 s and 100 s, its player values are still drifting (first player 496, 386, 358) and they drift
  TOWARDS the bucketed values (350), and the gap to the bucketed answer halves with each step in time. The largest
  gap is at the decisions facing a bet after two checks, where the exact run had the bettor's opponents calling too
  much early on and is still coming down.
- Two seeds agreeing is not a sign that the exact run is done. Both seeds are wrong in the same direction (a slow
  start with 150 times the river rows to fill), so they agree within 2 points at 5 s while both are 26 points from
  where they are heading.
- The bucketed run is within 4 points of its own 100 s answer after 5 s and within 2 after 20 s.

For an answer in 5 to 20 seconds, use buckets. `river_exact` needs minutes on this spot and is a tool for checking
the bucketing offline with long runs, which this measurement is too short to do.

Toy check with a known answer (a `cargo test`): river start, two players, the bettor holds the nuts or nothing half
and half, the other a bluff catcher, one pot-sized bet. 100,000 iterations (0.1 s): the nuts bet 100%, the bluff
bets 50%, the catcher calls 50%, all within 0.03; values 75 / 25 of a pot of 100 within 2.

## Not verified

- Distance from equilibrium. There is no best-response calculation. Two seeds agreeing is not proof. This holds
  for turn and river starts as well: with three or more players there is no equilibrium guarantee, and no
  exploitability was measured on any street. The only later-street result checked against a known answer is the
  two-player river toy above.
- Turn and river starts against the heads-up solver, or against any other solver.
- Turn starts with exact river hands: not built. The river under a turn start is bucketed, and those river
  strategies were not inspected.
- A chain of solves (flop dump, then turn, then river) on a real hand, beyond the small test that feeds a flop
  dump's ranges into a turn start. Ranges that come in rounded to three places, and the buckets being cut from the
  narrowed ranges, were not studied.
- The stored-output test (`flop_start_is_unchanged`) on anything but an Apple-silicon Mac; it should hold wherever
  f32 arithmetic is IEEE, which was not tried.
- Agreement with the heads-up solver on a two-player spot.
- Any run on a GitHub Actions runner: speeds above are from a laptop.
- Runs longer than 8 seconds or beyond 1.2M iterations; 4 and 5 players beyond one second (their strategies were
  not read); 6 players never run.
- What lost updates between threads do to the result (only speed was measured, for one second).
- Whether the buckets are good enough: turn and river strategies were not inspected.
- Side pots with unequal stacks: the code is there, every run used equal stacks.
- The hand ranker and range reader beyond their small unit tests (`cargo test`).
