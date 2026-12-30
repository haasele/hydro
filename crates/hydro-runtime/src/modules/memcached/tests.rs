#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
    use super::*;

    #[test]
    fn keys_are_validated() {
        assert!(validate_key("devices:1").is_ok());
        assert!(validate_key("a").is_ok());
        assert!(validate_key("").is_err());
        assert!(validate_key("a b").is_err());
        assert!(validate_key("a\tb").is_err());
        assert!(validate_key("a\rb").is_err());
        assert!(validate_key("\u{7f}").is_err());
        assert!(validate_key(&"k".repeat(MAX_KEY_LENGTH + 1)).is_err());
    }

    #[test]
    fn set_command_is_encoded_exactly() {
        let command = build_set_command("k1", b"hello", 60).unwrap();
        assert_eq!(command, b"set k1 0 60 5\r\nhello\r\n".to_vec());

        let empty = build_set_command("k", b"", 0).unwrap();
        assert_eq!(empty, b"set k 0 0 0\r\n\r\n".to_vec());

        assert!(build_set_command("bad key", b"v", 0).is_err());
    }

    #[test]
    fn values_accept_str_and_bytes() {
        exc::init();
        assert_eq!(
            value_argument(value::str_alloc("text".to_string())),
            Some(b"text".to_vec())
        );
        assert_eq!(
            value_argument(value::bytes_new(vec![0, 1, 2])),
            Some(vec![0, 1, 2])
        );
        assert_eq!(value_argument(TRUE), None);
        assert_eq!(value_argument(value::FALSE), None);
    }
