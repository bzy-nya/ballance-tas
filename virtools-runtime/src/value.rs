//! Parameter-manager value operations. Object IDs retain their type GUIDs.
use crate::assets::parameter::*;
use crate::{Error, Result};

pub fn class_for_type(guid: Guid) -> Option<u32> {
    Some(match guid {
        [0x30ec20ab, 0x6df6517d] => 1,
        [0x71d80779, 0x402f42f3] => 19,
        [0x5bdf2d37, 0x64ea731f] => 11,
        ENTITY_3D => 33,
        [0x5c0f151b, 0x6f0547fd] => 23,
        [0x024d52f1, 0x678223b2] => 52,
        [0x7ea4176d, 0x1b405d30] | [0x286b19db, 0x21185d4f] => 8,
        [0x40194410, 0x3a773f80] => 24,
        [0x4bf74e5e, 0x45f409ef] => 25,
        [0x4b81218b, 0x2eb7145e] => 26,
        [0x55ab12cd, 0x22ae6a8b] => 30,
        [0x155b2870, 0x183679f8] => 31,
        [0x24535345, 0x65d15229] => 32,
        [0x3cf24d6f, 0x216204f9] => 34,
        [0x11d87565, 0x5d0b7989] => 35,
        [0x4b6d412f, 0x5d1e1416] => 38,
        [0x4e5f22fc, 0x194709d4] => 39,
        [0x181671e3, 0x1bdc1503] => 27,
        [0x577e2ea8, 0x5b901969] => 28,
        [0x5c2e69e3, 0xfe156f09] => 29,
        [0x1072130b, 0x1f9572ba] => 43,
        [0x5cc5194f, 0x72342879] => 36,
        [0x35985c64, 0x51af1372] => 40,
        [0x362e4df8, 0x17443539] => 41,
        [0x10584787, 0x76932f77] => 21,
        [0x25ae6bd7, 0x7c8f73a2] => 10,
        [0x65706358, 0x63627b50] => 47,
        [0x23c8061b, 0x70033a27] => 37,
        [0x4ba1010e, 0x7abd6d02] => 42,
        [0x249530ed, 0x4c0865f3] => 22,
        [0x305b4e1c, 0x3da07ae6] => 13,
        [0x5bfa474d, 0x19e60236] => 16,
        [0x43476550, 0x11e52c0e] => 15,
        _ => return None,
    })
}
pub fn type_for_class(class: u32) -> Option<Guid> {
    Some(match class {
        19 => [0x71d80779, 0x402f42f3],
        21 => [0x10584787, 0x76932f77],
        23 => [0x5c0f151b, 0x6f0547fd],
        33 => ENTITY_3D,
        34 => [0x3cf24d6f, 0x216204f9],
        35 => [0x11d87565, 0x5d0b7989],
        38 => [0x4b6d412f, 0x5d1e1416],
        39 => [0x4e5f22fc, 0x194709d4],
        40 => [0x35985c64, 0x51af1372],
        41 => [0x362e4df8, 0x17443539],
        42 => [0x4ba1010e, 0x7abd6d02],
        43 => [0x1072130b, 0x1f9572ba],
        52 => [0x024d52f1, 0x678223b2],
        _ => return None,
    })
}

pub fn is_child_class(mut class: u32, parent: u32) -> bool {
    for _ in 0..16 {
        if class == parent {
            return true;
        }
        class = match class {
            2..=6 | 9 | 11..=13 | 20 | 45..=46 | 48..=49 | 51 => 1,
            8 | 15..=16 | 19 => 11,
            10 | 21 | 23..=24 | 30..=32 | 47 | 52 => 19,
            18 => 16,
            25..=26 => 24,
            27 | 33 => 47,
            28 => 27,
            29 => 28,
            22 | 34 | 36..=38 | 40..=41 | 43 | 50 => 33,
            35 => 34,
            39 => 38,
            42 => 41,
            53 => 32,
            _ => return false,
        };
    }
    false
}

pub fn float_type(guid: Guid) -> bool {
    matches!(guid, FLOAT | TIME | ANGLE | PERCENTAGE)
}

impl Value {
    pub fn bytes(guid: Guid, bytes: impl Into<Vec<u8>>) -> Self {
        Self {
            guid,
            stored: StoredValue::Bytes(bytes.into()),
        }
    }
    pub fn word(guid: Guid, value: u32) -> Self {
        Self::bytes(guid, value.to_le_bytes().to_vec())
    }
    pub fn integer(value: i32) -> Self {
        Self::word(INT, value as u32)
    }
    pub fn real(guid: Guid, value: f32) -> Self {
        Self::word(guid, value.to_bits())
    }
    pub fn truth(value: bool) -> Self {
        Self::word(BOOL, u32::from(value))
    }
    pub fn text(value: impl AsRef<[u8]>) -> Self {
        let mut bytes = value.as_ref().to_vec();
        bytes.push(0);
        Self::bytes(STRING, bytes)
    }
    pub fn object(guid: Guid, id: Option<u32>) -> Self {
        Self {
            guid,
            stored: StoredValue::Object(id),
        }
    }
    pub fn objects(guid: Guid, ids: impl IntoIterator<Item = Option<u32>>) -> Self {
        Self {
            guid,
            stored: StoredValue::Objects(ids.into_iter().collect()),
        }
    }
    pub fn object_array(&self) -> Result<&[Option<u32>]> {
        if let StoredValue::Objects(ids) = &self.stored {
            Ok(ids)
        } else {
            Err(Error("expected an object array".into()))
        }
    }
    pub fn floats(guid: Guid, values: impl IntoIterator<Item = f32>) -> Self {
        Self::bytes(
            guid,
            values
                .into_iter()
                .flat_map(f32::to_le_bytes)
                .collect::<Vec<_>>(),
        )
    }
    pub fn as_word(&self) -> Result<u32> {
        match &self.stored {
            StoredValue::Bytes(bytes) if bytes.len() == 4 => {
                Ok(u32::from_le_bytes(bytes[..].try_into().unwrap()))
            }
            StoredValue::Object(id) => Ok(id.unwrap_or(0)),
            _ => Err(Error(format!("expected a DWORD, got {:?}", self.guid))),
        }
    }
    pub fn as_int(&self) -> Result<i32> {
        Ok(self.as_word()? as i32)
    }
    pub fn as_scalar(&self) -> Result<f32> {
        if float_type(self.guid) {
            Ok(f32::from_bits(self.as_word()?))
        } else {
            Ok(if self.guid == BOOL {
                f32::from(self.as_word()? != 0)
            } else {
                self.as_int()? as f32
            })
        }
    }
    pub fn object_id(&self) -> Result<Option<u32>> {
        if let StoredValue::Object(id) = self.stored {
            return Ok(id);
        }
        Err(Error("expected an object parameter".into()))
    }
    pub fn float_values(&self) -> Result<Vec<f32>> {
        let StoredValue::Bytes(bytes) = &self.stored else {
            return Err(Error("expected float storage".into()));
        };
        if bytes.len() % 4 != 0 {
            return Err(Error("unaligned float storage".into()));
        }
        Ok(bytes
            .as_chunks::<4>()
            .0
            .iter()
            .map(|p| f32::from_le_bytes(*p))
            .collect())
    }
    pub fn zero(guid: Guid) -> Result<Self> {
        if class_for_type(guid).is_some() {
            return Ok(Self::object(guid, None));
        }
        let size = match guid {
            OBJECT_ARRAY => return Ok(Self::objects(guid, [])),
            STRING => return Ok(Self::text([])),
            BOOL | FLOAT | TIME | ANGLE | PERCENTAGE | INT | COMP_OPERATOR | BINARY_OPERATOR => 4,
            VECTOR2 => 8,
            VECTOR | [0x13b01b3c, 0x1942583e] => 12,
            COLOR | QUATERNION | RECT => 16,
            MATRIX => 64,
            [0x668649c8, 0x283e2ee1] => 24,
            _ => return Err(Error(format!("unregistered parameter default {guid:08x?}"))),
        };
        Ok(Self::bytes(guid, vec![0; size]))
    }
}

pub fn convert(value: &Value, target: Guid) -> Result<Value> {
    if value.guid == target {
        return Ok(value.clone());
    }
    if matches!(value.stored, StoredValue::Object(_)) && class_for_type(target).is_some() {
        let mut value = value.clone();
        value.guid = target;
        return Ok(value);
    }
    // Boolean derives from Integer in CKParameterManager. CopyValue uses
    // the DWORD copier in either direction, preserving noncanonical truth
    // values as well as zero/one (not a numeric or textual conversion).
    if matches!((value.guid, target), (BOOL, INT) | (INT, BOOL)) {
        return Ok(Value::word(target, value.as_word()?));
    }
    if target == INT && float_type(value.guid) {
        let v = value.as_scalar()?;
        let integer =
            if !v.is_finite() || f64::from(v) < -2147483648.0 || f64::from(v) > 2147483647.0 {
                i32::MIN
            } else {
                v.trunc() as i32
            };
        return Ok(Value::integer(integer));
    }
    if float_type(target) && (float_type(value.guid) || value.guid == INT) {
        return Ok(Value::real(target, value.as_scalar()?));
    }
    if value.guid == STRING {
        let text = String::from_utf8_lossy(value.string()?);
        let s = text.trim_start_matches([' ', '\t', '\n', '\r', '\u{000b}', '\u{000c}']);
        if target == INT {
            let mut result = 0u32;
            let negative = s.starts_with('-');
            let digits = if s.starts_with(['-', '+']) {
                &s[1..]
            } else {
                s
            };
            for b in digits.bytes().take_while(u8::is_ascii_digit) {
                result = result.wrapping_mul(10).wrapping_add(u32::from(b - b'0'));
            }
            return Ok(Value::integer(if negative {
                result.wrapping_neg()
            } else {
                result
            } as i32));
        }
        if target == BOOL {
            return Ok(Value::truth(text.eq_ignore_ascii_case("true")));
        }
        if float_type(target) {
            let end = (0..=s.len())
                .rev()
                .find(|&i| s.is_char_boundary(i) && s[..i].parse::<f32>().is_ok())
                .unwrap_or(0);
            let mut number = s[..end].parse::<f32>().unwrap_or(0.0);
            if target == PERCENTAGE {
                number *= 0.01_f32;
            }
            return Ok(Value::real(target, number));
        }
    }
    if target == STRING {
        let text = match value.guid {
            INT => value.as_int()?.to_string(),
            BOOL => {
                if value.boolean()? {
                    "TRUE".into()
                } else {
                    "FALSE".into()
                }
            }
            FLOAT | ANGLE => format_g(value.as_scalar()?)?,
            PERCENTAGE => format!("{}%", format_g(value.as_scalar()? * 100.0)?),
            TIME => {
                let ms = convert(value, INT)?.as_int()?;
                let padded = |value: i32, width: usize| {
                    if value < 0 {
                        format!("-{:0width$}", value.unsigned_abs())
                    } else {
                        format!("{value:0width$}")
                    }
                };
                format!(
                    "{}m {}s {}ms",
                    padded(ms / 60000, 2),
                    padded(ms % 60000 / 1000, 2),
                    padded(ms % 1000, 3)
                )
            }
            _ => return Err(Error(format!("no string conversion for {:?}", value.guid))),
        };
        return Ok(Value::text(text));
    }
    Err(Error(format!(
        "parameter conversion {:?} -> {target:?} is not registered",
        value.guid
    )))
}

fn format_g(value: f32) -> Result<String> {
    if !value.is_finite() {
        return Err(Error(
            "non-finite MSVCRT float formatting is not implemented".into(),
        ));
    }
    if value == 0.0 {
        return Ok(if value.is_sign_negative() {
            "-0".into()
        } else {
            "0".into()
        });
    }
    let text = format!("{value:.5e}");
    let (mantissa, exp) = text.split_once('e').unwrap();
    let exponent: i32 = exp.parse().unwrap();
    if (-4..6).contains(&exponent) {
        let text = format!("{:.*}", (5 - exponent).max(0) as usize, value);
        return Ok(if text.contains('.') {
            text.trim_end_matches('0').trim_end_matches('.').into()
        } else {
            text
        });
    }
    Ok(format!(
        "{}e{}{:02}",
        mantissa.trim_end_matches('0').trim_end_matches('.'),
        if exponent < 0 { '-' } else { '+' },
        exponent.abs()
    ))
}
