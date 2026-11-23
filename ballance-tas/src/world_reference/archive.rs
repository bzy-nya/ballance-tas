use flate2::read::GzDecoder;
use std::{
    fs::File,
    io::{self, BufReader, Read, copy, sink},
    path::Path,
};

pub type Error = Box<dyn std::error::Error>;
type Gzip = BufReader<GzDecoder<BufReader<File>>>;

/// Stream one tar member without extracting a multi-gigabyte world dump.
pub struct Member {
    stream: Gzip,
    remaining: u64,
}
impl Member {
    pub fn open(path: &Path, wanted: &str) -> Result<Self, Error> {
        let mut stream = BufReader::new(GzDecoder::new(BufReader::new(File::open(path)?)));
        loop {
            let mut h = [0; 512];
            stream.read_exact(&mut h)?;
            if h.iter().all(|b| *b == 0) {
                return Err(format!("missing tar member {wanted}").into());
            }
            let octal = |bytes: &[u8]| -> Result<u64, Error> {
                Ok(u64::from_str_radix(
                    std::str::from_utf8(bytes)?.trim_matches(['\0', ' ']),
                    8,
                )?)
            };
            let checksum = octal(&h[148..156])?;
            let sum: u64 = h
                .iter()
                .enumerate()
                .map(|(i, b)| {
                    if (148..156).contains(&i) {
                        32
                    } else {
                        u64::from(*b)
                    }
                })
                .sum();
            if checksum != sum {
                return Err("invalid tar header checksum".into());
            }
            let string = |bytes: &[u8]| -> Result<String, Error> {
                let end = bytes.iter().position(|b| *b == 0).unwrap_or(bytes.len());
                Ok(std::str::from_utf8(&bytes[..end])?.to_owned())
            };
            let mut name = string(&h[..100])?;
            let prefix = string(&h[345..500])?;
            if !prefix.is_empty() {
                name = format!("{prefix}/{name}");
            }
            let size = octal(&h[124..136])?;
            if name.trim_start_matches("./") == wanted && matches!(h[156], 0 | b'0') {
                return Ok(Self {
                    stream,
                    remaining: size,
                });
            }
            let padded = size.checked_add(511).ok_or("tar size overflow")? / 512 * 512;
            if copy(&mut (&mut stream).take(padded), &mut sink())? != padded {
                return Err("truncated tar member".into());
            }
        }
    }
}
impl Read for Member {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        let size = out
            .len()
            .min(self.remaining.min(usize::MAX as u64) as usize);
        if size == 0 {
            return Ok(0);
        }
        let n = self.stream.read(&mut out[..size])?;
        if n == 0 {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "truncated tar member",
            ));
        }
        self.remaining -= n as u64;
        Ok(n)
    }
}
