//! Rust-only, no C# counterpart: the two pyramid steps of the fusion on planes of `f32`, with the binomial kernel
//! `[1 4 6 4 1] / 16`. Edges repeat. A value depends only on its neighbourhood, so a strip that starts on a multiple of
//! `2^levels` gives the same bytes away from its cut edges as the whole frame.

/// Elements below which a step is not worth a thread.
const PARALLEL_FROM: usize = 4096;

/// The size of a plane.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Size {
    pub(super) width: usize,
    pub(super) height: usize,
}

impl Size {
    pub(super) fn len(self) -> usize {
        self.width * self.height
    }

    /// The next level up.
    pub(super) fn reduced(self) -> Self {
        Self {
            width: self.width.div_ceil(2),
            height: self.height.div_ceil(2),
        }
    }
}

/// Threads that share the rows of a plane, each with a scratch row of its own.
#[derive(Debug)]
pub(super) struct Workers {
    scratch: Vec<f32>,
    row: usize,
}

impl Workers {
    /// For `threads` threads and scratch rows of `row` values; `None` when there is no memory.
    pub(super) fn new(threads: usize, row: usize) -> Option<Self> {
        let len = threads.max(1).checked_mul(row.max(1))?;
        let mut scratch = Vec::new();
        scratch.try_reserve_exact(len).ok()?;
        scratch.resize(len, 0.0);
        Some(Self {
            scratch,
            row: row.max(1),
        })
    }

    /// Calls `work(row_index, row, scratch)` for every row of `row_len` elements of `data`.
    pub(super) fn rows<T: Send>(
        &mut self,
        data: &mut [T],
        row_len: usize,
        work: impl Fn(usize, &mut [T], &mut [f32]) + Sync,
    ) {
        if row_len == 0 || data.is_empty() {
            return;
        }
        let rows = data.len() / row_len;
        let threads = self.scratch.len() / self.row;
        let band = if data.len() < PARALLEL_FROM {
            rows
        } else {
            rows.div_ceil(threads.max(1))
        }
        .max(1);
        let work = &work;
        let mut bands = data
            .chunks_mut(band.saturating_mul(row_len))
            .zip(self.scratch.chunks_mut(self.row))
            .enumerate();
        std::thread::scope(|scope| {
            let own = bands.next();
            for (index, (part, scratch)) in bands {
                scope.spawn(move || run_band(index * band, part, row_len, scratch, work));
            }
            if let Some((_, (part, scratch))) = own {
                run_band(0, part, row_len, scratch, work);
            }
        });
    }
}

fn run_band<T>(
    first: usize,
    part: &mut [T],
    row_len: usize,
    scratch: &mut [f32],
    work: &(impl Fn(usize, &mut [T], &mut [f32]) + Sync),
) {
    for (index, row) in part.chunks_mut(row_len).enumerate() {
        work(first + index, row, scratch);
    }
}

/// `src` (of `size`) blurred and halved into `dst` (of `size.reduced()`). The scratch rows hold `size.width` values.
pub(super) fn reduce(src: &[f32], size: Size, dst: &mut [f32], workers: &mut Workers) {
    let Size { width, height } = size;
    if width == 0 || height == 0 {
        return;
    }
    workers.rows(dst, size.reduced().width, |y, out, scratch| {
        let line = |offset: usize| {
            let row = (2 * y + offset).saturating_sub(2).min(height - 1);
            &src[row * width..(row + 1) * width]
        };
        let lines = [line(0), line(1), line(2), line(3), line(4)];
        let blurred = &mut scratch[..width];
        for (x, value) in blurred.iter_mut().enumerate() {
            *value = (lines[0][x] + lines[4][x] + 4.0 * (lines[1][x] + lines[3][x]) + 6.0 * lines[2][x]) / 16.0;
        }
        for (x, value) in out.iter_mut().enumerate() {
            let at = |offset: usize| blurred[(2 * x + offset).saturating_sub(2).min(width - 1)];
            *value = (at(0) + at(4) + 4.0 * (at(1) + at(3)) + 6.0 * at(2)) / 16.0;
        }
    });
}

/// Row `y` of the expansion of `coarse`, still of the coarse width.
fn expand_down(coarse: &[f32], size: Size, y: usize, line: &mut [f32]) {
    let Size { width, height } = size;
    let row = |at: usize| {
        let at = at.min(height - 1);
        &coarse[at * width..(at + 1) * width]
    };
    let centre = y / 2;
    if y % 2 == 0 {
        let (before, at, after) = (row(centre.saturating_sub(1)), row(centre), row(centre + 1));
        for (x, value) in line.iter_mut().enumerate() {
            *value = (before[x] + 6.0 * at[x] + after[x]) / 8.0;
        }
    } else {
        let (at, after) = (row(centre), row(centre + 1));
        for (x, value) in line.iter_mut().enumerate() {
            *value = (at[x] + after[x]) / 2.0;
        }
    }
}

/// The value at column `x` of a row made by [`expand_down`].
fn expand_across(line: &[f32], x: usize) -> f32 {
    let last = line.len() - 1;
    let centre = x / 2;
    if x % 2 == 0 {
        (line[centre.saturating_sub(1)] + 6.0 * line[centre] + line[(centre + 1).min(last)]) / 8.0
    } else {
        (line[centre] + line[(centre + 1).min(last)]) / 2.0
    }
}

/// `dst` (of `size`) plus the expansion of `coarse` (of `size.reduced()`).
pub(super) fn add_expanded(dst: &mut [f32], size: Size, coarse: &[f32], workers: &mut Workers) {
    let small = size.reduced();
    if size.len() == 0 {
        return;
    }
    workers.rows(dst, size.width, |y, out, scratch| {
        let line = &mut scratch[..small.width];
        expand_down(coarse, small, y, line);
        for (x, value) in out.iter_mut().enumerate() {
            *value += expand_across(line, x);
        }
    });
}

/// `sum` plus `weight` times what `fine` has that the expansion of `coarse` (of `size.reduced()`) lacks.
pub(super) fn add_laplacian(
    sum: &mut [f32],
    size: Size,
    fine: &[f32],
    coarse: &[f32],
    weight: &[f32],
    workers: &mut Workers,
) {
    let small = size.reduced();
    if size.len() == 0 {
        return;
    }
    workers.rows(sum, size.width, |y, out, scratch| {
        let line = &mut scratch[..small.width];
        expand_down(coarse, small, y, line);
        let start = y * size.width;
        for (x, value) in out.iter_mut().enumerate() {
            *value += (fine[start + x] - expand_across(line, x)) * weight[start + x];
        }
    });
}
