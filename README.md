# khsolve

A small command-line wrapper around [postflop-solver](https://github.com/b-inary/postflop-solver): it reads one no-limit hold'em
spot as JSON on standard input (two ranges, a board, the pot, the stacks, bet sizes) and prints the solved strategy as JSON.

The `solve` workflow solves a list of spots in parallel on GitHub's runners and uploads one result file per spot.
`run_shard.js` names each file by the first 32 hex digits of `sha256(JSON.stringify(spot))`.

    cd khsolve && cargo build --release
    ./target/release/khsolve < spot.json

Licensed AGPL-3.0, as postflop-solver is.
