use virtools_runtime::{assets::parameter::*, value::convert};

#[test]
fn boolean_integer_copy_preserves_the_inherited_dword() {
    for word in [0, 1, 2, u32::MAX] {
        let boolean = Value::word(BOOL, word);
        let integer = convert(&boolean, INT).unwrap();
        assert_eq!(integer.as_word().unwrap(), word);
        assert_eq!(convert(&integer, BOOL).unwrap(), boolean);
    }
}

#[test]
fn text_numbers_use_one_optional_sign_and_boolean_text_keeps_whitespace() {
    for (text, expected) in [
        (" -42tail", -42),
        ("--1", 0),
        ("+-1", 0),
        ("4294967297", 1),
        ("2147483648", i32::MIN),
    ] {
        assert_eq!(
            convert(&Value::text(text), INT).unwrap().as_int().unwrap(),
            expected
        );
    }
    for (text, expected) in [
        ("TRUE", true),
        ("true", true),
        (" True", false),
        ("TRUE ", false),
    ] {
        assert_eq!(
            convert(&Value::text(text), BOOL)
                .unwrap()
                .boolean()
                .unwrap(),
            expected
        );
    }
}
#[test]
fn string_formatting_preserves_signed_zero_rounding_carry_and_negative_time() {
    for (value, expected) in [
        (-0.0, "-0"),
        (999999.9, "1e+06"),
        (0.0001, "0.0001"),
        (1.25, "1.25"),
    ] {
        assert_eq!(
            convert(&Value::real(FLOAT, value), STRING)
                .unwrap()
                .string()
                .unwrap(),
            expected.as_bytes()
        );
    }
    assert_eq!(
        convert(&Value::real(TIME, -61002.0), STRING)
            .unwrap()
            .string()
            .unwrap(),
        b"-01m -01s -002ms"
    );
    assert!(convert(&Value::real(FLOAT, f32::INFINITY), STRING).is_err());
    assert_eq!(
        convert(&Value::real(FLOAT, f32::NAN), INT)
            .unwrap()
            .as_int()
            .unwrap(),
        i32::MIN
    );
}
