//! Words on the bootloader's own picture, until the Display service takes the panel over: the
//! only place an unfinished port can say where it stopped.

mod font {
    include!(env!("VIOLET_GLYPHS_RS"));
    pub fn columns(c: u8) -> [u8; 5] {
        let find = |c: u8| ALPHABET.iter().position(|&a| a == c).map(|i| GLYPHS[i]);
        find(c).or_else(|| find(c.to_ascii_uppercase())).unwrap_or([127, 65, 65, 65, 127])
    }
}

const SCALE: usize = 3;
const CELL: usize = 6 * SCALE;
const LINE: usize = 11 * SCALE;
const MARGIN: usize = 24;

pub struct Screen {
    pixels: *mut u32,
    /// Pixels from one row to the next.
    stride: usize,
    width: usize,
    height: usize,
    y: usize,
}

impl Screen {
    /// `pixels` is `stride` x `height` words of mapped memory.
    pub const unsafe fn new(pixels: *mut u32, stride: usize, width: usize, height: usize) -> Self {
        // Below the camera hole.
        Screen { pixels, stride, width, height, y: 200 }
    }

    /// One line of text, over black; the next goes below it.
    pub fn line(&mut self, text: &str, colour: u32) {
        if self.y + LINE > self.height {
            return;
        }
        let row = |y: usize| y * self.stride;
        for y in self.y..self.y + LINE {
            for x in 0..self.width {
                unsafe { self.pixels.add(row(y) + x).write_volatile(0xff00_0000) };
            }
        }
        for (i, c) in text.bytes().enumerate() {
            let left = MARGIN + i * CELL;
            if left + CELL > self.width {
                break;
            }
            for (column, bits) in font::columns(c).into_iter().enumerate() {
                for bit in (0..7).filter(|b| bits >> b & 1 != 0) {
                    for dy in 0..SCALE {
                        for dx in 0..SCALE {
                            let at = row(self.y + bit * SCALE + dy) + left + column * SCALE + dx;
                            unsafe { self.pixels.add(at).write_volatile(0xff00_0000 | colour) };
                        }
                    }
                }
            }
        }
        self.y += LINE;
    }
}
