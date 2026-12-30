#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
use super::*;

fn data_row(value: Option<&str>) -> Vec<u8> {
    let mut payload = Vec::new();
    payload.extend_from_slice(&1i16.to_be_bytes());
    match value {
        Some(text) => {
            payload.extend_from_slice(&(text.len() as i32).to_be_bytes());
            payload.extend_from_slice(text.as_bytes());
        }
        None => payload.extend_from_slice(&(-1i32).to_be_bytes()),
    }
    payload
}

/// Builds a two-column `DataRow` payload.
fn data_row2(id: Option<&str>, uuid: Option<&str>) -> Vec<u8> {
    let mut payload = Vec::new();
    payload.extend_from_slice(&2i16.to_be_bytes());
    for value in [id, uuid] {
        match value {
            Some(text) => {
                payload.extend_from_slice(&(text.len() as i32).to_be_bytes());
                payload.extend_from_slice(text.as_bytes());
            }
            None => payload.extend_from_slice(&(-1i32).to_be_bytes()),
        }
    }
    payload
}

#[test]
fn identifiers_are_restricted() {
    assert!(validate_identifier("devices").is_ok());
    assert!(validate_identifier("_devices_2").is_ok());
    assert!(validate_identifier("").is_err());
    assert!(validate_identifier("1devices").is_err());
    assert!(validate_identifier("devices;drop").is_err());
    assert!(validate_identifier("devices\n").is_err());
    assert!(validate_identifier("dev ices").is_err());
    assert!(validate_identifier("dévices").is_err());
}

#[test]
fn literals_are_escaped() {
    assert_eq!(escape_sql_literal("O'Brien").unwrap(), "O''Brien");
    assert_eq!(escape_sql_literal("plain").unwrap(), "plain");
    assert!(escape_sql_literal("line\nbreak").is_err());
    assert!(escape_sql_literal("nul\0byte").is_err());
}

#[test]
fn insert_statement_matches_contract() {
    let sql = build_insert_sql("devices", "a'b", "aa:bb", "v1").unwrap();
    assert_eq!(
        sql,
        "INSERT INTO devices (uuid, mac, firmware, created_at, updated_at) \
         VALUES ('a''b','aa:bb','v1', now(), now()) RETURNING id"
    );
    assert!(build_insert_sql("bad table", "u", "m", "f").is_err());
}

#[test]
fn data_row_parses_first_column() {
    assert_eq!(parse_data_row_i64(&data_row(Some("42"))).unwrap(), 42);
    assert_eq!(parse_data_row_i64(&data_row(Some("-7"))).unwrap(), -7);
    assert!(parse_data_row_i64(&data_row(None)).is_err());
    assert!(parse_data_row_i64(&data_row(Some("nope"))).is_err());
    assert!(parse_data_row_i64(&[]).is_err());
    // Truncated value: declared length exceeds the payload.
    let mut truncated = data_row(Some("12"));
    truncated.truncate(truncated.len() - 1);
    assert!(parse_data_row_i64(&truncated).is_err());
}

#[test]
fn two_column_data_row_parses_id_and_uuid() {
    let payload = data_row2(Some("42"), Some("8f14e45f-ceea-467a-9c15-02b8d5e5b0a1"));
    assert_eq!(
        parse_data_row_id_uuid(&payload).unwrap(),
        (42, "8f14e45f-ceea-467a-9c15-02b8d5e5b0a1".to_string())
    );
    // A negative id still round-trips; the server emits plain digits.
    let payload = data_row2(Some("-7"), Some("abc"));
    assert_eq!(
        parse_data_row_id_uuid(&payload).unwrap(),
        (-7, "abc".to_string())
    );
}

#[test]
fn two_column_data_row_rejects_null_columns() {
    let payload = data_row2(None, Some("abc"));
    assert!(parse_data_row_id_uuid(&payload).is_err());
    let payload = data_row2(Some("42"), None);
    assert!(parse_data_row_id_uuid(&payload).is_err());
}

#[test]
fn two_column_data_row_rejects_truncation() {
    assert!(parse_data_row_id_uuid(&[]).is_err());
    // Only one column is declared.
    assert!(parse_data_row_id_uuid(&1i16.to_be_bytes()).is_err());
    // Declared uuid length exceeds the available bytes.
    let mut payload = data_row2(Some("42"), Some("abc"));
    payload.truncate(payload.len() - 1);
    assert!(parse_data_row_id_uuid(&payload).is_err());
    // Declared uuid length alone is truncated.
    let mut payload = data_row2(Some("42"), Some("abc"));
    payload.truncate(2 + 2 + 4 + 2 + 2);
    assert!(parse_data_row_id_uuid(&payload).is_err());
    // Non-numeric id.
    let payload = data_row2(Some("nope"), Some("abc"));
    assert!(parse_data_row_id_uuid(&payload).is_err());
}

#[test]
fn insert_device_statement_matches_contract() {
    let sql = build_insert_device_sql("devices", "aa'bb", "v1").unwrap();
    assert_eq!(
        sql,
        "INSERT INTO devices (uuid, mac, firmware, created_at, updated_at) \
         VALUES (gen_random_uuid(),'aa''bb','v1', now(), now()) RETURNING id, uuid"
    );
    assert!(build_insert_device_sql("bad table", "m", "f").is_err());
    assert!(build_insert_device_sql("devices", "m\nac", "f").is_err());
}

#[test]
fn error_response_reads_message_field() {
    let payload = b"SERROR\0Mrelation \"x\" does not exist\0\0";
    assert_eq!(
        error_response(payload),
        "postgres error: relation \"x\" does not exist"
    );
    assert_eq!(error_response(b"\0"), "postgres error");
}

#[test]
fn startup_packet_frames_parameters() {
    let message = startup_message("user", "db");
    let length = i32::from_be_bytes([message[0], message[1], message[2], message[3]]);
    assert_eq!(length as usize, message.len());
    assert_eq!(&message[4..8], &PROTOCOL_VERSION_3.to_be_bytes());
    assert!(message.ends_with(b"user\0user\0database\0db\0\0"));
}
