const POLYNOMIAL: u32 = 0xEDB8_8320;
const BYTE_VALUES: usize = 256;
const LANES: usize = 8;
const BYTE_BITS: u32 = 8;
const BYTE_MASK: u32 = 0xFF;
const TABLES: [[u32; BYTE_VALUES]; LANES] = tables();

const fn tables() -> [[u32; BYTE_VALUES]; LANES] {
    let mut tables = [[0; BYTE_VALUES]; LANES];
    let mut value = 0;
    while value < BYTE_VALUES {
        let mut crc = value as u32;
        let mut bit = 0;
        while bit < BYTE_BITS {
            crc = if crc & 1 == 1 {
                (crc >> 1) ^ POLYNOMIAL
            } else {
                crc >> 1
            };
            bit += 1;
        }
        tables[0][value] = crc;
        value += 1;
    }
    let mut lane = 1;
    while lane < LANES {
        let mut value = 0;
        while value < BYTE_VALUES {
            let previous = tables[lane - 1][value];
            tables[lane][value] =
                (previous >> BYTE_BITS) ^ tables[0][(previous & BYTE_MASK) as usize];
            value += 1;
        }
        lane += 1;
    }
    tables
}

fn entry(lane: usize, word: u32, shift: u32) -> u32 {
    TABLES[lane][((word >> shift) & BYTE_MASK) as usize]
}

#[derive(Clone, Copy, Debug)]
pub struct Crc32(u32);

impl Default for Crc32 {
    fn default() -> Self {
        Self(u32::MAX)
    }
}

impl Crc32 {
    pub fn update(&mut self, data: &[u8]) {
        let mut crc = self.0;
        let (chunks, remainder) = data.as_chunks::<LANES>();
        for chunk in chunks {
            let low = u32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]) ^ crc;
            let high = u32::from_le_bytes([chunk[4], chunk[5], chunk[6], chunk[7]]);
            crc = entry(7, low, 0)
                ^ entry(6, low, 8)
                ^ entry(5, low, 16)
                ^ entry(4, low, 24)
                ^ entry(3, high, 0)
                ^ entry(2, high, 8)
                ^ entry(1, high, 16)
                ^ entry(0, high, 24);
        }
        for &byte in remainder {
            crc = entry(0, crc ^ u32::from(byte), 0) ^ (crc >> BYTE_BITS);
        }
        self.0 = crc;
    }

    pub fn finish(self) -> u32 {
        !self.0
    }

    pub fn of(data: &[u8]) -> u32 {
        let mut crc = Self::default();
        crc.update(data);
        crc.finish()
    }
}
