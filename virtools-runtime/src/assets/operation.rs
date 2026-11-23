//! CKParameterOperation::Load: saved lazy operations, not behavior nodes.
use std::collections::BTreeMap;

use super::geometry::reference;
use super::nmo::{Cursor, Document};
use super::parameter::Guid;
use crate::{Error, Result};

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Operation {
    pub guid: Guid,
    pub inputs: [Option<u32>; 2],
    pub output: u32,
}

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
