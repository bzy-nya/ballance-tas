use super::parameter::Guid;
use super::{
    geometry::reference,
    nmo::{Cursor, Document},
};
use crate::{Error, Result};
use ballance_host::scene::operation::{Expression, Operator};

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Operation {
    pub guid: Guid,
    pub inputs: [Option<u32>; 2],
    pub output: u32,
}

pub fn operator(guid: Guid) -> Operator {
    match guid {
        [0x33cc6b49, 0x3589282b] => Operator::Add,
        [0x67641171, 0x6499077a] => Operator::Subtract,
        [0x38996b85, 0x334e35c2] => Operator::Multiply,
        [0x748c3502, 0x0fea0cf1] => Operator::Divide,
        [0x2a3f4ab6, 0x753a4a20] => Operator::Remainder,
        [0x6ea214cb, 0x43be6b56] => Operator::Min,
        [0x428009b4, 0x1caa5c78] => Operator::Convert,
        [0x556a69af, 0x076e3f09] => Operator::Length,
        [0x389f72bd, 0x7aef3482] => Operator::Y,
        [0x35aa0ddb, 0x7a5e3335] => Operator::Class,
        [0x599203f6, 0x23b06096] => Operator::FindObject,
        [0xfb556b23, 0x69b22a75] => Operator::Rows,
        [0x551c20ba, 0x20da6d50] => Operator::ScriptCount,
        [0x250020d4, 0x10d51b91] => Operator::Script,
        [0x5939156e, 0x62ab3472] => Operator::Name,
        [0x44df6f61, 0x5f8f55c8] => Operator::MemberCount,
        [0x660f5c52, 0x0adf7be9] => Operator::Member,
        [0x6a5c5061, 0x5efe7428] => Operator::Mesh,
        [0x765f7aa3, 0x33d679b2] => Operator::Materials,
        [0x0f9e20cc, 0x6ea10a47] => Operator::Diffuse,
        [0x13684596, 0x0ab57f34] => Operator::Emissive,
        [0x6b8c78bd, 0x7b846d3c] => Operator::Material,
        [0x4bc87aea, 0x6b5b643e] => Operator::Position,
        [0x472851ba, 0x5ccc2831] => Operator::Matrix,
        [0x31a7649f, 0x305e5164] => Operator::Bounds,
        _ => Operator::Unsupported,
    }
}

impl From<&Operation> for Expression {
    fn from(op: &Operation) -> Self {
        Self {
            operator: operator(op.guid),
            inputs: op.inputs,
            output: op.output,
        }
    }
}

use std::collections::BTreeMap;
pub fn decode(document: &Document) -> Result<BTreeMap<u32, Operation>> {
    let mut operations = BTreeMap::new();
    for (index, object) in document.objects.iter().enumerate() {
        if object.class_id != 4 {
            continue;
        }
        let chunk = object
            .chunk
            .as_ref()
            .ok_or_else(|| Error("missing operation chunk".into()))?;
        let operation = if let Some(data) = chunk.section(0x400)? {
            let mut cursor = Cursor::new(data);
            let guid = [cursor.word()?, cursor.word()?];
            let refs = cursor.list(true)?;
            if refs.len() != 3 {
                return Err(Error(
                    "operation must store two input references and an output".into(),
                ));
            }
            cursor.finish()?;
            Operation {
                guid,
                inputs: [reference(refs[0]), reference(refs[1])],
                output: reference(refs[2]).ok_or_else(|| Error("null operation output".into()))?,
            }
        } else {
            let guid = chunk
                .section(0x100)?
                .ok_or_else(|| Error("operation has no GUID".into()))?;
            let mut guid = Cursor::new(guid);
            let guid = [guid.word()?, guid.word()?];
            let mut inputs = Cursor::new(
                chunk
                    .section(0x40)?
                    .ok_or_else(|| Error("operation has no inputs".into()))?,
            );
            let inputs = [reference(inputs.word()?), reference(inputs.word()?)];
            let mut output = Cursor::new(
                chunk
                    .section(0x80)?
                    .ok_or_else(|| Error("operation has no output".into()))?,
            );
            let output =
                reference(output.word()?).ok_or_else(|| Error("null operation output".into()))?;
            Operation {
                guid,
                inputs,
                output,
            }
        };
        for (id, class) in operation
            .inputs
            .into_iter()
            .flatten()
            .map(|id| (id, 2))
            .chain([(operation.output, 3)])
        {
            if !document
                .objects
                .get(id as usize)
                .is_some_and(|object| object.class_id == class)
            {
                return Err(Error(format!(
                    "operation {index} has invalid parameter {id}"
                )));
            }
        }
        operations.insert(index as u32, operation);
    }
    Ok(operations)
}
