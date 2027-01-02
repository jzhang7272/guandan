# guandan_rl (vendored)

The network behind the Hard bot, and the small rules engine it needs, from
[guandan-rl](https://github.com/wlx7/guandan-rl) v1.16.2, commit
`f2fe08e22f3b8a9a7f5a3697b2b2ac74dfc03b37`. MIT license: see `LICENSE`,
which must stay with these files.

| File | Where it's from |
|---|---|
| `src/cards.rs`, `moves.rs`, `features.rs`, `game.rs` | Unchanged copies |
| `src/net.rs` | Trimmed from `src/fastnet.rs`. Our changes are marked `CHANGED`. |
| `net.f16` | The weights of `python/guandan/models/guandan-medium.pt` (SHA-256 `832a58374d015a2cee74867fc3b0d21597ccebd5db184bba3aabfd94dd062ca0`) as plain half-precision numbers. The belief and oracle parts, used only in search and training, are left out. |
| `expected.txt` | For 95 fixed positions, the best move and its score according to the original code. `src/bot/hard.rs` tests against it. |

Left out: the searches, training, the Python bindings, the server and the
app. This crate has no dependencies, and reads no files and no network.
