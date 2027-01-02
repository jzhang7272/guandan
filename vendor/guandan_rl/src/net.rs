//! guandan-rl's network, trimmed from its `src/fastnet.rs` to what playing
//! needs: score every legal move of one position. Dropped: the searches, the
//! belief and oracle heads, and training data. Changes from the original are
//! marked `CHANGED`; the rest is copied as is.

use std::collections::HashMap;

use crate::features::*;
use crate::game::*;
use crate::moves::*;

/// The LSTM size `evaluate` has room for (the network's is 384).
const MAX_LSTM: usize = 512;
/// How many moves of history this network reads (its config's `hist_len`).
const NET_HIST_LEN: usize = 96;

/// A linear layer. CHANGED: the original keeps every table twice, by row and
/// by column. Only the last layer (one output) is read by row, so the others
/// keep just `wt`.
struct FastLin {
    n_in: usize,
    n_out: usize,
    /// `[n_out * n_in]`, for the last layer only (otherwise empty).
    w: Vec<f32>,
    /// `[n_in * n_out]`.
    wt: Vec<f32>,
    b: Vec<f32>,
}

impl FastLin {
    fn new(w: Vec<f32>, b: Vec<f32>, n_out: usize, n_in: usize) -> Result<Self, String> {
        if w.len() != n_out * n_in || b.len() != n_out {
            return Err("a layer's weights have the wrong size".into());
        }
        let mut wt = vec![0f32; n_in * n_out];
        for o in 0..n_out {
            for i in 0..n_in {
                wt[i * n_out + o] = w[o * n_in + i];
            }
        }
        let w = if n_out == 1 { w } else { Vec::new() };
        Ok(FastLin { n_in, n_out, w, wt, b })
    }

    /// `y += W[:, off + idx]` for binary `{0, 1}` feature slices.
    #[inline]
    fn add_bits(&self, bits: &[u8], off: usize, y: &mut [f32]) {
        let n_out = self.n_out;
        for (i, &v) in bits.iter().enumerate() {
            if v != 0 {
                let row = &self.wt[(off + i) * n_out..(off + i + 1) * n_out];
                add_assign_slice(y, row);
            }
        }
    }

    /// `y += W[:, off..off+x.len()] * x`, skipping exact zeros (ideal after ReLU).
    #[inline]
    fn add_sparse_f32(&self, x: &[f32], off: usize, y: &mut [f32]) {
        let n_out = self.n_out;
        for (i, &v) in x.iter().enumerate() {
            if v != 0.0 {
                let row = &self.wt[(off + i) * n_out..(off + i + 1) * n_out];
                axpy_slice(v, row, y);
            }
        }
    }

    /// `y = W * x + b` skipping zeros in `x` (fast when `n_out >= 64` and `x` is post-ReLU).
    #[inline]
    fn forward_sparse(&self, x: &[f32], y: &mut [f32]) {
        y[..self.n_out].copy_from_slice(&self.b);
        self.add_sparse_f32(x, 0, &mut y[..self.n_out]);
    }

    /// Scalar output (`n_out == 1`) dot product.
    #[inline]
    fn dot1(&self, x: &[f32]) -> f32 {
        debug_assert_eq!(self.n_out, 1);
        self.b[0] + dot_slice(&self.w[..self.n_in], &x[..self.n_in])
    }
}

#[cfg(target_arch = "x86_64")]
#[inline]
fn has_avx2_fma() -> bool {
    use std::sync::atomic::{AtomicU8, Ordering};
    static FLAG: AtomicU8 = AtomicU8::new(0);
    let v = FLAG.load(Ordering::Relaxed);
    if v != 0 {
        return v == 2;
    }
    let ok = std::arch::is_x86_feature_detected!("avx2") && std::arch::is_x86_feature_detected!("fma");
    FLAG.store(if ok { 2 } else { 1 }, Ordering::Relaxed);
    ok
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2,fma")]
unsafe fn add_assign_avx2(y: &mut [f32], x: &[f32]) {
    use std::arch::x86_64::*;
    let n = y.len().min(x.len());
    let yp = y.as_mut_ptr();
    let xp = x.as_ptr();
    let mut i = 0usize;
    while i + 16 <= n {
        let vy0 = _mm256_loadu_ps(yp.add(i));
        let vx0 = _mm256_loadu_ps(xp.add(i));
        _mm256_storeu_ps(yp.add(i), _mm256_add_ps(vy0, vx0));
        let vy1 = _mm256_loadu_ps(yp.add(i + 8));
        let vx1 = _mm256_loadu_ps(xp.add(i + 8));
        _mm256_storeu_ps(yp.add(i + 8), _mm256_add_ps(vy1, vx1));
        i += 16;
    }
    while i + 8 <= n {
        let vy = _mm256_loadu_ps(yp.add(i));
        let vx = _mm256_loadu_ps(xp.add(i));
        _mm256_storeu_ps(yp.add(i), _mm256_add_ps(vy, vx));
        i += 8;
    }
    while i < n {
        *yp.add(i) += *xp.add(i);
        i += 1;
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2,fma")]
unsafe fn axpy_avx2(a: f32, x: &[f32], y: &mut [f32]) {
    use std::arch::x86_64::*;
    let n = y.len().min(x.len());
    let yp = y.as_mut_ptr();
    let xp = x.as_ptr();
    let va = _mm256_set1_ps(a);
    let mut i = 0usize;
    while i + 16 <= n {
        let vy0 = _mm256_loadu_ps(yp.add(i));
        let vx0 = _mm256_loadu_ps(xp.add(i));
        _mm256_storeu_ps(yp.add(i), _mm256_fmadd_ps(va, vx0, vy0));
        let vy1 = _mm256_loadu_ps(yp.add(i + 8));
        let vx1 = _mm256_loadu_ps(xp.add(i + 8));
        _mm256_storeu_ps(yp.add(i + 8), _mm256_fmadd_ps(va, vx1, vy1));
        i += 16;
    }
    while i + 8 <= n {
        let vy = _mm256_loadu_ps(yp.add(i));
        let vx = _mm256_loadu_ps(xp.add(i));
        _mm256_storeu_ps(yp.add(i), _mm256_fmadd_ps(va, vx, vy));
        i += 8;
    }
    while i < n {
        *yp.add(i) += a * *xp.add(i);
        i += 1;
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2,fma")]
unsafe fn dot_avx2(a: &[f32], b: &[f32]) -> f32 {
    use std::arch::x86_64::*;
    let n = a.len().min(b.len());
    let ap = a.as_ptr();
    let bp = b.as_ptr();
    let mut acc0 = _mm256_setzero_ps();
    let mut acc1 = _mm256_setzero_ps();
    let mut i = 0usize;
    while i + 16 <= n {
        acc0 = _mm256_fmadd_ps(_mm256_loadu_ps(ap.add(i)), _mm256_loadu_ps(bp.add(i)), acc0);
        acc1 = _mm256_fmadd_ps(_mm256_loadu_ps(ap.add(i + 8)), _mm256_loadu_ps(bp.add(i + 8)), acc1);
        i += 16;
    }
    while i + 8 <= n {
        acc0 = _mm256_fmadd_ps(_mm256_loadu_ps(ap.add(i)), _mm256_loadu_ps(bp.add(i)), acc0);
        i += 8;
    }
    let sum8 = _mm256_add_ps(acc0, acc1);
    let mut tmp = [0f32; 8];
    _mm256_storeu_ps(tmp.as_mut_ptr(), sum8);
    let mut t = tmp.iter().sum::<f32>();
    while i < n {
        t += *ap.add(i) * *bp.add(i);
        i += 1;
    }
    t
}

#[inline]
fn add_assign_slice(y: &mut [f32], x: &[f32]) {
    #[cfg(target_arch = "x86_64")]
    {
        if has_avx2_fma() {
            unsafe { add_assign_avx2(y, x) };
            return;
        }
    }
    let n = y.len().min(x.len());
    let (cy, ry) = y[..n].split_at_mut(n - n % 8);
    let (cx, rx) = x[..n].split_at(n - n % 8);
    for (ys, xs) in cy.chunks_exact_mut(8).zip(cx.chunks_exact(8)) {
        for k in 0..8 {
            ys[k] += xs[k];
        }
    }
    for (yi, &xi) in ry.iter_mut().zip(rx.iter()) {
        *yi += xi;
    }
}

#[inline]
fn axpy_slice(a: f32, x: &[f32], y: &mut [f32]) {
    #[cfg(target_arch = "x86_64")]
    {
        if has_avx2_fma() {
            unsafe { axpy_avx2(a, x, y) };
            return;
        }
    }
    let n = y.len().min(x.len());
    let (cy, ry) = y[..n].split_at_mut(n - n % 8);
    let (cx, rx) = x[..n].split_at(n - n % 8);
    for (ys, xs) in cy.chunks_exact_mut(8).zip(cx.chunks_exact(8)) {
        for k in 0..8 {
            ys[k] += a * xs[k];
        }
    }
    for (yi, &xi) in ry.iter_mut().zip(rx.iter()) {
        *yi += a * xi;
    }
}

#[inline]
fn dot_slice(a: &[f32], b: &[f32]) -> f32 {
    #[cfg(target_arch = "x86_64")]
    {
        if has_avx2_fma() {
            return unsafe { dot_avx2(a, b) };
        }
    }
    let mut s = [0f32; 8];
    let n = a.len().min(b.len());
    let (ca, ra) = a[..n].split_at(n - n % 8);
    let (cb, rb) = b[..n].split_at(n - n % 8);
    for (x, y) in ca.chunks_exact(8).zip(cb.chunks_exact(8)) {
        for k in 0..8 {
            s[k] += x[k] * y[k];
        }
    }
    let mut t: f32 = s.iter().sum();
    for (&x, &y) in ra.iter().zip(rb.iter()) {
        t += x * y;
    }
    t
}

#[inline]
fn fast_sigmoid(x: f32) -> f32 {
    0.5 * ((0.5 * x).tanh() + 1.0)
}

#[inline]
fn relu_inplace(x: &mut [f32]) {
    for v in x {
        if *v < 0.0 {
            *v = 0.0;
        }
    }
}

/// Compact representation of one history move: the seat `player` who played it, plus the
/// non-zero indices in `0..136` (`cards108 + kind + key`, at most 14 active bits).
/// Seat-relative index `136 + ((player + 4 - me) & 3)` is added on the fly per seat!
#[derive(Clone, Copy)]
struct CompactHistMove {
    player: u8,
    len: u8,
    nz: [u8; 16],
}

impl CompactHistMove {
    #[inline]
    fn from_move(player: u8, m: &Move) -> Self {
        let mut h = [0u8; 54];
        for &c in &m.cards {
            h[c as usize] += 1;
        }
        let mut nz = [0u8; 16];
        let mut len = 0usize;
        for t in 0..54usize {
            let c = h[t];
            if c >= 1 {
                nz[len] = (2 * t) as u8;
                len += 1;
            }
            if c >= 2 {
                nz[len] = (2 * t + 1) as u8;
                len += 1;
            }
        }
        let ku = m.kind as usize;
        if ku < NUM_KINDS {
            nz[len] = (108 + ku) as u8;
            len += 1;
        }
        let keyu = m.key as usize;
        if keyu < 16 {
            nz[len] = (120 + keyu) as u8;
            len += 1;
        }
        CompactHistMove { player, len: len as u8, nz }
    }
}

/// Working buffers for one position. CHANGED: one seat's LSTM state instead
/// of four.
struct Scratch {
    gates: Vec<f32>,
    s_buf: [u8; STATE_DIM],
    a_buf: [u8; ACTION_DIM],
    mlp_a: Vec<f32>,
    mlp_b: Vec<f32>,
    z_buf: Vec<f32>,
    head_base: Vec<f32>,
    head_a: Vec<f32>,
    head_b: Vec<f32>,
    q_buf: Vec<f32>,
}

/// The network. `evaluate` scores every legal move for the player to act.
pub struct Net {
    l: usize,
    z_dim: usize,
    s_in: usize,
    a_in: usize,
    w_ih: FastLin,
    w_hh: FastLin,
    b_lstm: Vec<f32>,
    state_mlp: Vec<FastLin>,
    head: Vec<FastLin>,
    /// CHANGED: the LSTM state `(h, c)` after 0, 1, 2 … steps of blank
    /// padding. The original works these out again for every decision.
    pads: Vec<(Vec<f32>, Vec<f32>)>,
}

/// A weight table: its values, rows and columns.
type Table = (Vec<f32>, usize, usize);

/// IEEE half precision to f32 (finite values; the weights have no others).
fn half_to_f32(h: u16) -> f32 {
    let exponent = i32::from((h >> 10) & 31);
    let fraction = f32::from(h & 1023);
    let size = match exponent {
        0 => fraction * 2f32.powi(-24),
        _ => (1.0 + fraction / 1024.0) * 2f32.powi(exponent - 15),
    };
    if h >> 15 == 1 { -size } else { size }
}

/// Reads `net.f16`: one `name rows columns` line per table, a blank line,
/// then every table's values in that order as little-endian half floats.
fn read_tables(bytes: &[u8]) -> Result<HashMap<String, Table>, String> {
    let end = bytes.windows(2).position(|w| w == b"\n\n").ok_or("no header")?;
    let header = std::str::from_utf8(&bytes[..end]).map_err(|e| e.to_string())?;
    let mut rest = &bytes[end + 2..];
    let mut tables = HashMap::new();
    for line in header.lines() {
        let mut parts = line.split(' ');
        let name = parts.next().ok_or("no table name")?;
        let mut size = || parts.next().and_then(|n| n.parse::<usize>().ok()).ok_or("no table size");
        let (rows, columns) = (size()?, size()?);
        let (raw, after) = rest.split_at_checked(2 * rows * columns).ok_or("weights cut short")?;
        rest = after;
        let values = raw.chunks_exact(2).map(|b| half_to_f32(u16::from_le_bytes([b[0], b[1]]))).collect();
        tables.insert(name.to_string(), (values, rows, columns));
    }
    if rest.is_empty() { Ok(tables) } else { Err("weights too long".into()) }
}

impl Net {
    /// CHANGED: loads the plain `net.f16` (see `read_tables`).
    pub fn from_bytes(bytes: &[u8]) -> Result<Net, String> {
        let mut tables = read_tables(bytes)?;
        let mut take = |name: &str| tables.remove(name).ok_or(format!("no table {name}"));
        let mut layer = |name: &str| {
            let (w, n_out, n_in) = take(&format!("{name}.weight"))?;
            FastLin::new(w, take(&format!("{name}.bias"))?.0, n_out, n_in)
        };
        let state_mlp = vec![layer("state_mlp.0")?, layer("state_mlp.2")?];
        let head = vec![layer("head.0.0")?, layer("head.0.2")?, layer("head.0.4")?, layer("head.0.6")?, layer("head.1")?];
        let (w_ih, gates, hist_dim) = take("lstm.weight_ih_l0")?;
        let (w_hh, gates2, l) = take("lstm.weight_hh_l0")?;
        let (b_ih, b_hh) = (take("lstm.bias_ih_l0")?.0, take("lstm.bias_hh_l0")?.0);
        let b_lstm: Vec<f32> = b_ih.iter().zip(&b_hh).map(|(a, b)| a + b).collect();
        let z_dim = state_mlp[1].n_out;
        let fits = l <= MAX_LSTM
            && gates == 4 * l
            && gates2 == 4 * l
            && b_lstm.len() == 4 * l
            && hist_dim == HIST_DIM
            && state_mlp[0].n_in == STATE_DIM + l
            && state_mlp[1].n_in == state_mlp[0].n_out
            && head[0].n_in == z_dim + ACTION_DIM
            && head.windows(2).all(|pair| pair[1].n_in == pair[0].n_out)
            && head[4].n_out == 1;
        if !fits {
            return Err("the tables don't fit together".into());
        }
        let mut net = Net {
            l,
            z_dim,
            s_in: STATE_DIM,
            a_in: ACTION_DIM,
            w_ih: FastLin::new(w_ih, vec![0.0; 4 * l], 4 * l, HIST_DIM)?,
            w_hh: FastLin::new(w_hh, vec![0.0; 4 * l], 4 * l, l)?,
            b_lstm,
            state_mlp,
            head,
            pads: Vec::new(),
        };
        let (mut h, mut c, mut g) = (vec![0f32; l], vec![0f32; l], vec![0f32; 4 * l]);
        let mut pads = vec![(h.clone(), c.clone())];
        for _ in 0..NET_HIST_LEN {
            net.lstm_step_zero(&mut h, &mut c, &mut g);
            pads.push((h.clone(), c.clone()));
        }
        net.pads = pads;
        Ok(net)
    }

    /// The legal moves of the player to act, and the network's score for
    /// each: the expected result for their team, in units of 3 levels.
    pub fn evaluate(&self, g: &Game) -> (Vec<Move>, Vec<f32>) {
        let me = g.current;
        let moves = g.legal_moves();
        if moves.is_empty() {
            return (moves, vec![]);
        }
        let widest = |layers: &[FastLin]| layers.iter().map(|l| l.n_out).max().unwrap_or(0);
        let (max_mlp, max_head) = (widest(&self.state_mlp), widest(&self.head));
        let mut sc = Scratch {
            gates: vec![0f32; 4 * self.l],
            s_buf: [0u8; STATE_DIM],
            a_buf: [0u8; ACTION_DIM],
            mlp_a: vec![0f32; max_mlp],
            mlp_b: vec![0f32; max_mlp],
            z_buf: vec![0f32; self.z_dim],
            head_base: vec![0f32; self.head[0].n_out],
            head_a: vec![0f32; max_head],
            head_b: vec![0f32; max_head],
            q_buf: Vec::with_capacity(moves.len()),
        };
        // The history's most recent moves, after as much padding as fills
        // the network's window.
        let recent = &g.history[g.history.len().saturating_sub(NET_HIST_LEN)..];
        let (mut h, mut c) = self.pads[NET_HIST_LEN - recent.len()].clone();
        for (player, m) in recent {
            self.lstm_step_compact(me, &CompactHistMove::from_move(*player, m), &mut h, &mut c, &mut sc.gates);
        }
        encode_state(g, me, &mut sc.s_buf);
        self.state_to_z(&h, &mut sc);
        self.score_moves(g, me, &moves, &mut sc);
        (moves, sc.q_buf)
    }

    /// Step `(h, c)` one LSTM tick on an all-zero padding row (`x = 0`).
    #[inline]
    fn lstm_step_zero(&self, h: &mut [f32], c: &mut [f32], gates: &mut [f32]) {
        let l = self.l;
        gates.copy_from_slice(&self.b_lstm);
        self.w_hh.add_sparse_f32(&h[..l], 0, gates);
        for k in 0..l {
            let i = fast_sigmoid(gates[k]);
            let f = fast_sigmoid(gates[l + k]);
            let gg = gates[2 * l + k].tanh();
            let o = fast_sigmoid(gates[3 * l + k]);
            let ck = f * c[k] + i * gg;
            c[k] = ck;
            h[k] = o * ck.tanh();
        }
    }

    /// Step `(h, c)` one LSTM tick on `cm` from `seat`'s perspective.
    #[inline]
    fn lstm_step_compact(&self, seat: u8, cm: &CompactHistMove, h: &mut [f32], c: &mut [f32], gates: &mut [f32]) {
        let l = self.l;
        let n_out = 4 * l;
        gates.copy_from_slice(&self.b_lstm);
        for &idx in &cm.nz[..cm.len as usize] {
            let u = idx as usize;
            add_assign_slice(gates, &self.w_ih.wt[u * n_out..(u + 1) * n_out]);
        }
        let rel_idx = 136 + (((cm.player + 4 - seat) & 3) as usize);
        add_assign_slice(gates, &self.w_ih.wt[rel_idx * n_out..(rel_idx + 1) * n_out]);
        self.w_hh.add_sparse_f32(&h[..l], 0, gates);
        for k in 0..l {
            let i = fast_sigmoid(gates[k]);
            let f = fast_sigmoid(gates[l + k]);
            let gg = gates[2 * l + k].tanh();
            let o = fast_sigmoid(gates[3 * l + k]);
            let ck = f * c[k] + i * gg;
            c[k] = ck;
            h[k] = o * ck.tanh();
        }
    }

    /// Compute `z` from `sc.s_buf` (`[STATE_DIM]`) and `h_lstm` (`[l]`) into `sc.z_buf`.
    #[inline]
    fn state_to_z(&self, h_lstm: &[f32], sc: &mut Scratch) {
        let first = &self.state_mlp[0];
        sc.mlp_a[..first.n_out].copy_from_slice(&first.b);
        first.add_bits(&sc.s_buf[..self.s_in], 0, &mut sc.mlp_a[..first.n_out]);
        first.add_sparse_f32(&h_lstm[..self.l], self.s_in, &mut sc.mlp_a[..first.n_out]);
        relu_inplace(&mut sc.mlp_a[..first.n_out]);

        let mut prev_len = first.n_out;
        for (idx, lin) in self.state_mlp[1..].iter().enumerate() {
            if idx % 2 == 0 {
                lin.forward_sparse(&sc.mlp_a[..prev_len], &mut sc.mlp_b[..lin.n_out]);
                relu_inplace(&mut sc.mlp_b[..lin.n_out]);
            } else {
                lin.forward_sparse(&sc.mlp_b[..prev_len], &mut sc.mlp_a[..lin.n_out]);
                relu_inplace(&mut sc.mlp_a[..lin.n_out]);
            }
            prev_len = lin.n_out;
        }
        if (self.state_mlp.len() - 1) % 2 == 0 {
            sc.z_buf.copy_from_slice(&sc.mlp_a[..self.z_dim]);
        } else {
            sc.z_buf.copy_from_slice(&sc.mlp_b[..self.z_dim]);
        }
    }

    /// Score all `moves` at `g` for `me` given `sc.z_buf`, writing Q (in units of 3 levels) into `sc.q_buf`
    /// and returning the argmax move index.
    #[inline]
    fn score_moves(&self, g: &Game, me: u8, moves: &[Move], sc: &mut Scratch) -> usize {
        let h0 = &self.head[0];
        let n0 = h0.n_out;
        sc.head_base[..n0].copy_from_slice(&h0.b);
        h0.add_sparse_f32(&sc.z_buf, 0, &mut sc.head_base[..n0]);

        sc.q_buf.clear();
        let n_layers = self.head.len();
        let mut best_i = 0usize;
        let mut best_q = f32::NEG_INFINITY;

        for (mi, mv) in moves.iter().enumerate() {
            encode_action(g, me, mv, &mut sc.a_buf);
            if n_layers == 1 {
                // Degenerate 1-layer head
                let mut v = sc.head_base[0];
                for (ai, &bit) in sc.a_buf[..self.a_in].iter().enumerate() {
                    if bit != 0 {
                        v += h0.wt[(self.z_dim + ai) * n0];
                    }
                }
                sc.q_buf.push(v);
                if v > best_q {
                    best_q = v;
                    best_i = mi;
                }
                continue;
            }
            sc.head_a[..n0].copy_from_slice(&sc.head_base[..n0]);
            h0.add_bits(&sc.a_buf[..self.a_in], self.z_dim, &mut sc.head_a[..n0]);
            relu_inplace(&mut sc.head_a[..n0]);

            let mut cur_len = n0;
            let mid_count = n_layers - 2; // hidden layers before the final scalar linear layer
            for j in 0..mid_count {
                let lin = &self.head[1 + j];
                if j % 2 == 0 {
                    lin.forward_sparse(&sc.head_a[..cur_len], &mut sc.head_b[..lin.n_out]);
                    relu_inplace(&mut sc.head_b[..lin.n_out]);
                } else {
                    lin.forward_sparse(&sc.head_b[..cur_len], &mut sc.head_a[..lin.n_out]);
                    relu_inplace(&mut sc.head_a[..lin.n_out]);
                }
                cur_len = lin.n_out;
            }
            let last = &self.head[n_layers - 1];
            let qv = if mid_count % 2 == 0 {
                last.dot1(&sc.head_a[..cur_len])
            } else {
                last.dot1(&sc.head_b[..cur_len])
            };
            sc.q_buf.push(qv);
            if qv > best_q {
                best_q = qv;
                best_i = mi;
            }
        }
        best_i
    }
}
