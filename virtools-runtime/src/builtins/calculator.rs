//! Calculator expression compiler. Precedence follows the prototype, including
//! subtraction binding more tightly than addition and division than multiplication.
use crate::{
    Result,
    assets::parameter::*,
    behavior::{BlockContext, BlockResult},
    host::RuntimeContext,
};
use std::sync::Arc;
#[derive(Debug, Clone)]
enum Instruction {
    Number(f32),
    Input(usize),
    Operation(u8),
}
#[derive(Debug, Clone)]
pub(crate) struct Program(Vec<Instruction>);
#[derive(Debug, Clone, Copy)]
struct Number {
    v: [f32; 3],
    vector: bool,
}
impl Number {
    fn scalar(value: f32) -> Self {
        Self {
            v: [value, 0.0, 0.0],
            vector: false,
        }
    }
}
struct Parser {
    source: Vec<u8>,
    at: usize,
    program: Vec<Instruction>,
}
impl Parser {
    fn expression(&mut self, min: u8, depth: usize) -> std::result::Result<(), ()> {
        if depth > 256 || self.program.len() > 256 {
            return Err(());
        }
        if self.source.get(self.at) == Some(&b'(') {
            self.at += 1;
            self.expression(0, depth + 1)?;
            if self.source.get(self.at) != Some(&b')') {
                return Err(());
            }
            self.at += 1;
        } else if let Some((tag, op)) = [
            ("SIN(", b's'),
            ("COS(", b'c'),
            ("TAN(", b't'),
            ("ABS(", b'a'),
            ("SQRT(", b'q'),
            ("ASIN(", b'i'),
            ("ACOS(", b'o'),
            ("ATAN(", b'r'),
            ("LN(", b'l'),
            ("EXP(", b'e'),
        ]
        .into_iter()
        .find(|(tag, _)| self.source[self.at..].starts_with(tag.as_bytes()))
        {
            self.at += tag.len();
            self.expression(0, depth + 1)?;
            if self.source.get(self.at) != Some(&b')') {
                return Err(());
            }
            self.at += 1;
            self.program.push(Instruction::Operation(op));
        } else if self.source[self.at..].starts_with(b"PI") {
            self.at += 2;
            self.program.push(Instruction::Number(std::f32::consts::PI));
        } else {
            let token = *self.source.get(self.at).ok_or(())?;
            if token.is_ascii_uppercase() {
                self.at += 1;
                self.program
                    .push(Instruction::Input(usize::from(token - b'A') + 1));
            } else if token == b'-'
                && self
                    .source
                    .get(self.at + 1)
                    .is_none_or(|b| !b.is_ascii_digit() && *b != b'.')
            {
                self.at += 1;
                self.program.push(Instruction::Number(0.0));
                self.expression(4, depth + 1)?;
                self.program.push(Instruction::Operation(b'-'));
            } else {
                let start = self.at;
                if token == b'-' {
                    self.at += 1;
                }
                while self
                    .source
                    .get(self.at)
                    .is_some_and(|b| b.is_ascii_digit() || *b == b'.')
                {
                    self.at += 1;
                }
                if self.source.get(self.at) == Some(&b'E') {
                    self.at += 1;
                    if self
                        .source
                        .get(self.at)
                        .is_some_and(|b| matches!(b, b'+' | b'-'))
                    {
                        self.at += 1;
                    }
                    while self.source.get(self.at).is_some_and(u8::is_ascii_digit) {
                        self.at += 1;
                    }
                }
                if self.at == start {
                    return Err(());
                }
                let text = std::str::from_utf8(&self.source[start..self.at]).map_err(|_| ())?;
                let number = text.parse::<f64>().map_err(|_| ())? as f32;
                self.program.push(Instruction::Number(number));
            }
        }
        while let Some(&op) = self.source.get(self.at) {
            if op == b'.'
                && self
                    .source
                    .get(self.at + 1)
                    .is_some_and(|b| matches!(b, b'X' | b'Y' | b'Z'))
            {
                if 7 < min {
                    break;
                }
                self.program
                    .push(Instruction::Operation(self.source[self.at + 1]));
                self.at += 2;
                continue;
            }
            let precedence = match op {
                b'+' => 2,
                b'-' => 3,
                b'*' => 4,
                b'/' | b'\\' => 5,
                b'^' => 6,
                _ => break,
            };
            if precedence < min {
                break;
            }
            self.at += 1;
            self.expression(precedence + 1, depth + 1)?;
            self.program.push(Instruction::Operation(op));
        }
        Ok(())
    }
}
impl Program {
    fn compile(source: &[u8]) -> std::result::Result<Self, ()> {
        let mut p = Parser {
            source: source
                .iter()
                .filter(|b| !b.is_ascii_whitespace())
                .map(u8::to_ascii_uppercase)
                .collect(),
            at: 0,
            program: vec![],
        };
        p.expression(0, 0)?;
        if p.at != p.source.len() {
            return Err(());
        }
        Ok(Self(p.program))
    }
    fn evaluate(
        &self,
        mut input: impl FnMut(usize) -> std::result::Result<Number, ()>,
        modern: bool,
    ) -> std::result::Result<Number, ()> {
        let mut stack = Vec::with_capacity(self.0.len());
        for instruction in &self.0 {
            match *instruction {
                Instruction::Number(value) => stack.push(Number::scalar(value)),
                Instruction::Input(slot) => stack.push(input(slot)?),
                Instruction::Operation(op) => {
                    let right = stack.pop().ok_or(())?;
                    let b = right.v;
                    let result = if matches!(op, b'+' | b'-' | b'*' | b'/' | b'^' | b'\\') {
                        let left = stack.pop().ok_or(())?;
                        let a = left.v;
                        match op {
                            b'+' | b'-' => {
                                if left.vector != right.vector {
                                    return Err(());
                                }
                                Number {
                                    v: std::array::from_fn(|i| {
                                        if op == b'+' { a[i] + b[i] } else { a[i] - b[i] }
                                    }),
                                    vector: left.vector,
                                }
                            }
                            b'*' => {
                                if left.vector && right.vector {
                                    Number::scalar((a[0] * b[0] + a[1] * b[1]) + a[2] * b[2])
                                } else if left.vector || right.vector {
                                    Number {
                                        v: std::array::from_fn(|i| {
                                            if left.vector {
                                                b[0] * a[i]
                                            } else {
                                                a[0] * b[i]
                                            }
                                        }),
                                        vector: true,
                                    }
                                } else {
                                    Number::scalar(a[0] * b[0])
                                }
                            }
                            b'/' => {
                                if b[..if right.vector { 3 } else { 1 }].contains(&0.0) {
                                    return Err(());
                                }
                                if left.vector && right.vector {
                                    Number::scalar((a[0] / b[0] + a[1] / b[1]) + a[2] / b[2])
                                } else if left.vector || right.vector {
                                    Number {
                                        v: std::array::from_fn(|i| {
                                            if left.vector {
                                                a[i] / b[0]
                                            } else {
                                                a[0] / b[i]
                                            }
                                        }),
                                        vector: true,
                                    }
                                } else {
                                    Number::scalar(a[0] / b[0])
                                }
                            }
                            b'^' => {
                                if left.vector && right.vector {
                                    let mut v = [
                                        a[1] * b[2] - b[1] * a[2],
                                        b[0] * a[2] - a[0] * b[2],
                                        a[0] * b[1] - b[0] * a[1],
                                    ];
                                    if !modern {
                                        v.iter_mut().for_each(|v| *v = -*v);
                                    }
                                    Number { v, vector: true }
                                } else {
                                    Number::scalar(a[0].powf(b[0]))
                                }
                            }
                            b'\\' => {
                                if b[0] == 0.0 {
                                    return Err(());
                                }
                                Number::scalar(a[0] % b[0])
                            }
                            _ => unreachable!(),
                        }
                    } else {
                        match op {
                            b'a' => Number {
                                v: b.map(f32::abs),
                                vector: right.vector,
                            },
                            b'X' | b'Y' | b'Z' => {
                                if !right.vector {
                                    return Err(());
                                }
                                Number::scalar(b[usize::from(op - b'X')])
                            }
                            _ => Number::scalar(match op {
                                b's' => b[0].sin(),
                                b'c' => b[0].cos(),
                                b't' => b[0].tan(),
                                b'r' => b[0].atan(),
                                b'e' => b[0].exp(),
                                b'q' if b[0] >= 0.0 => b[0].sqrt(),
                                b'i' if (-1.0..=1.0).contains(&b[0]) => b[0].asin(),
                                b'o' if (-1.0..=1.0).contains(&b[0]) => b[0].acos(),
                                b'l' if b[0] > 0.0 => b[0].ln(),
                                _ => return Err(()),
                            }),
                        }
                    };
                    stack.push(result);
                }
            }
        }
        if stack.len() != 1 {
            return Err(());
        }
        Ok(stack[0])
    }
}
pub(super) fn execute(c: &mut BlockContext<'_>, r: &RuntimeContext<'_>) -> Result<BlockResult> {
    c.consume_input(0)?;
    c.activate_output(0)?;
    let expression = c.input_value(0)?.string()?.to_vec();
    let id = r.global(c.node)?;
    let cached = r
        .scene
        .borrow()
        .calculators
        .get(&id)
        .filter(|(text, _)| *text == expression)
        .map(|(_, program)| program.clone());
    let program = if let Some(program) = cached {
        program
    } else {
        match Program::compile(&expression) {
            Ok(program) => {
                let program = Arc::new(program);
                r.scene
                    .borrow_mut()
                    .calculators
                    .insert(id, (expression.clone(), program.clone()));
                c.set_local(0, Value::text(&expression))?;
                program
            }
            Err(()) => {
                r.scene.borrow_mut().diagnostics.push((
                    r.resource.into(),
                    c.node,
                    b"Syntax Error in CALCULATOR".to_vec(),
                ));
                c.set_local(0, Value::text("#####"))?;
                return Ok(BlockResult::Done);
            }
        }
    };
    let result = program.evaluate(
        |slot| {
            let value = c.input_value(slot).map_err(|_| ())?;
            if value.guid == VECTOR {
                Ok(Number {
                    v: value.vector().map_err(|_| ())?,
                    vector: true,
                })
            } else {
                Ok(Number::scalar(f32::from_bits(
                    value.as_word().map_err(|_| ())?,
                )))
            }
        },
        c.behavior.version.unwrap_or(0) >= 0x20000,
    );
    match result {
        Ok(result) => {
            let guid = c.output_value(0)?.guid;
            let width = if guid == VECTOR { 3 } else { 1 };
            c.set_output(0, Value::floats(guid, result.v[..width].iter().copied()))?;
        }
        Err(()) => r.scene.borrow_mut().diagnostics.push((
            r.resource.into(),
            c.node,
            b"Illegal Operation In CALCULATOR".to_vec(),
        )),
    }
    Ok(BlockResult::Done)
}
#[cfg(test)]
mod tests {
    use super::*;
    fn value(expression: &str) -> f32 {
        Program::compile(expression.as_bytes())
            .unwrap()
            .evaluate(|_| Err(()), true)
            .unwrap()
            .v[0]
    }
    #[test]
    fn native_precedence_and_scalar_functions() {
        assert_eq!(value("0.5+(2*0.01)"), 0.52);
        assert_eq!(value("16/2*2"), 16.0);
        assert_eq!(value("2^3^2"), 64.0);
        assert_eq!(value("32\\6"), 2.0);
        assert_eq!(value("ABS(-3)+SQRT(9)"), 6.0);
        assert!((value("sin(PI/2)") - 1.0).abs() < 1e-6);
        assert_eq!(value("-3^2"), 9.0);
    }
    #[test]
    fn vectors_cross_versions_components_and_native_division() {
        let p = Program::compile(b"a^b").unwrap();
        let input = |i| {
            Ok(Number {
                v: if i == 1 {
                    [1.0, 0.0, 0.0]
                } else {
                    [0.0, 1.0, 0.0]
                },
                vector: true,
            })
        };
        assert_eq!(p.evaluate(input, true).unwrap().v, [0.0, 0.0, 1.0]);
        assert_eq!(p.evaluate(input, false).unwrap().v, [0.0, 0.0, -1.0]);
        let p = Program::compile(b"a/b").unwrap();
        assert_eq!(
            p.evaluate(
                |_| Ok(Number {
                    v: [2.0; 3],
                    vector: true
                }),
                true
            )
            .unwrap()
            .v[0],
            3.0
        );
        assert_eq!(
            Program::compile(b"a.Y")
                .unwrap()
                .evaluate(input, true)
                .unwrap()
                .v[0],
            0.0
        );
        assert!(Program::compile(b"1+").is_err());
    }
}
