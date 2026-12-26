//! Overlapping tiles over an image, and the weighted join of what a model returns for them.

/// Largest width or height accepted.
pub const MAX_SIDE: u32 = 65_535;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Tile {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

/// One direction: where the tiles start and the sum of their ramps at every position.
#[derive(Debug, Clone)]
struct Axis {
    len: u32,
    overlap: u32,
    starts: Vec<u32>,
    sums: Vec<f32>,
}

impl Axis {
    fn new(size: u32, tile: u32, overlap: u32) -> Self {
        let len = tile.min(size);
        let mut starts = Vec::new();
        let mut start = 0;
        // When the image is larger than a tile, `len == tile > overlap`, so the step is positive.
        while start + len < size {
            starts.push(start);
            start += len - overlap;
        }
        starts.push(size - len);
        let mut axis = Self {
            len,
            overlap,
            starts,
            sums: vec![0.0; size as usize],
        };
        for &s in &axis.starts {
            for p in s..s + len {
                axis.sums[p as usize] += ramp(p - s, len, overlap);
            }
        }
        axis
    }

    /// Share of the tile that starts at `start` in position `p`; the shares of all tiles at `p` add to 1.
    fn weight(&self, start: u32, p: u32) -> f32 {
        match p.checked_sub(start) {
            Some(local) if local < self.len => match self.sums.get(p as usize) {
                Some(sum) => ramp(local, self.len, self.overlap) / sum,
                None => 0.0,
            },
            _ => 0.0,
        }
    }
}

/// Rises by one per pixel from either edge of the tile, up to the width of the overlap.
fn ramp(local: u32, len: u32, overlap: u32) -> f32 {
    (local + 1).min(len - local).min(overlap + 1) as f32
}

#[derive(Debug, Clone)]
pub struct Tiling {
    width: u32,
    height: u32,
    x: Axis,
    y: Axis,
}

impl Tiling {
    /// `None` for an empty or oversized image, an empty tile, or an overlap not smaller than the tile.
    pub fn new(width: u32, height: u32, tile: u32, overlap: u32) -> Option<Self> {
        let side_ok = |s: u32| s > 0 && s <= MAX_SIDE;
        if !side_ok(width) || !side_ok(height) || tile == 0 || overlap >= tile {
            return None;
        }
        Some(Self {
            width,
            height,
            x: Axis::new(width, tile, overlap),
            y: Axis::new(height, tile, overlap),
        })
    }

    /// Row by row.
    pub fn tiles(&self) -> Vec<Tile> {
        let (width, height) = (self.x.len, self.y.len);
        self.y
            .starts
            .iter()
            .flat_map(|&y| self.x.starts.iter().map(move |&x| Tile { x, y, width, height }))
            .collect()
    }

    /// Weight of `tile` at the image pixel (`x`, `y`); 0 outside the tile.
    pub fn weight(&self, tile: &Tile, x: u32, y: u32) -> f32 {
        self.x.weight(tile.x, x) * self.y.weight(tile.y, y)
    }

    /// Joins planar (channel, row, column) tile results, in [`Tiling::tiles`] order, into a planar image.
    /// `None` when the number or size of the results does not fit.
    pub fn join(&self, channels: usize, results: &[Vec<f32>]) -> Option<Vec<f32>> {
        let tiles = self.tiles();
        let (width, height) = (self.width as usize, self.height as usize);
        let plane = width.checked_mul(height)?;
        let tile_len = (self.x.len as usize)
            .checked_mul(self.y.len as usize)?
            .checked_mul(channels)?;
        if results.len() != tiles.len() || results.iter().any(|r| r.len() != tile_len) {
            return None;
        }
        let mut out = vec![0.0f32; plane.checked_mul(channels)?];
        for (tile, result) in tiles.iter().zip(results) {
            let mut values = result.iter();
            for channel in 0..channels {
                for y in tile.y..tile.y + tile.height {
                    for x in tile.x..tile.x + tile.width {
                        let at = channel * plane + y as usize * width + x as usize;
                        out[at] += self.weight(tile, x, y) * values.next()?;
                    }
                }
            }
        }
        Some(out)
    }
}
