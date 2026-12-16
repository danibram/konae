use konae_functions_executor::protocol::{
    Capability, ParentMessage, encode_parent, read_json_parent, read_parent,
};
use std::io::Cursor;

#[test]
fn json_worker_forwards_large_ordered_rows_without_changing_json() {
    let capability = Capability { generation: "g".into(), request: 1, token: "t".into() };
    for size in [1, 8192] {
        let rows = serde_json::json!([
            {}, {"id":"1","name":"café 🍉"}, {"Ok":"", "result":"x".repeat(size)},
            {"active":true,"id":i64::MIN,"name":"alpha","score":null},
            {"active":false,"id":u64::MAX,"score":0},
        ]);
        let message = ParentMessage::OperationResult {
            capability: capability.clone(),
            sequence: 3,
            result: Ok(rows.clone()),
        };
        let frame = encode_parent(&message).unwrap();
        let reply = read_json_parent(&mut Cursor::new(frame)).unwrap();
        assert_eq!(reply.reply_capability(), Some(&capability));
        if size == 1 {
            assert_eq!(reply.operation_result(&capability, 3), Some(Ok(rows)));
            continue;
        }
        assert!(encode_parent(&reply).is_err());
        let ParentMessage::OperationJson { sequence, json, .. } = reply else {
            panic!("expected validated rows");
        };
        assert_eq!(sequence, 3);
        assert_eq!(json, serde_json::to_string(&Ok::<_, String>(rows)).unwrap());
    }
}

#[test]
fn json_worker_keeps_normal_decoding_for_other_payloads() {
    for value in [
        r#"[{"v":0.12371134020618557}]"#, r#"[{"v":-0}]"#, r#"[{"v":1.0}]"#,
        r#"[{"v":1e2}]"#, r#"[{"v":18446744073709551616}]"#, r#"[{"v":-9223372036854775809}]"#,
        r#"[{"id":7,"v":1e999}]"#, r#"[{"v":[1,2]}]"#, r#"[{"v":false,"v":null}]"#,
        r#"[{"v":"a\nb"}]"#, r#"[{"v":{"a":"b"}}]"#, r#"[{"z":"1","a":"2"}]"#,
        r#"[{"v":"one","v":"two"}]"#, r#"[{"v":"\ud800"}]"#, r#"[1e999]"#, "[3,]",
    ] {
        let value = format!(r#"[{{"padding":"{}"}},{}"#, "x".repeat(8192), &value[1..]);
        let body = format!(
            r#"{{"kind":"OperationResult","capability":{{"generation":"g","request":1,"token":"t"}},"sequence":2,"result":{{"Ok":{value}}}}}"#,
        );
        let mut frame = (body.len() as u32).to_be_bytes().to_vec();
        frame.extend_from_slice(body.as_bytes());
        let expected = read_parent(&mut Cursor::new(&frame));
        let actual = read_json_parent(&mut Cursor::new(&frame));
        match (expected, actual) {
            (Ok(a), Ok(b)) => assert_eq!(encode_parent(&a).unwrap(), encode_parent(&b).unwrap()),
            (Err(_), Err(_)) => {}
            _ => panic!("different outcome for {value}"),
        }
    }
}

#[test]
fn json_worker_rejects_spoofed_or_malformed_envelopes() {
    let valid = r#"{"kind":"OperationResult","capability":{"generation":"g","request":1,"token":"t"},"sequence":1,"result":{"Ok":[]}}"#;
    for body in [
        valid.replace("OperationResult", "OperationJson")
            .replace(r#""result":{"Ok":[]}"#, r#""json":"{}""#),
        valid.replace("\"token\"", "\"extra\":true,\"token\""),
        valid.replace("\"sequence\":1", "\"sequence\":1,\"sequence\":2"),
        valid.replace("\"sequence\":1", "\"sequence\":1,\"extra\":true"),
        valid.replace("\"Ok\":[]", "\"Ok\":[],\"Err\":\"cancelled\""),
        format!("{valid}null"),
    ] {
        let body = body.replace(r#""t""#, &format!(r#""{}""#, "t".repeat(8192)));
        let mut frame = (body.len() as u32).to_be_bytes().to_vec();
        frame.extend_from_slice(body.as_bytes());
        assert!(read_json_parent(&mut Cursor::new(frame)).is_err(), "{body}");
    }
}
