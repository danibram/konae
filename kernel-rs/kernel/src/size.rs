use std::cmp::Reverse;
use std::collections::HashMap;

const MIB: usize = 1024 * 1024;
const MB: usize = 1_000_000;

pub const MAX_DECODED_ARTIFACT_BYTES: usize = 16 * MIB;
pub const MAX_RELEASE_JSON_BYTES: usize = 26 * MB;
pub const MAX_OWNER_UPLOAD_BYTES: usize = 32 * MIB;

pub use MAX_DECODED_ARTIFACT_BYTES as ARTIFACT_BYTES;
pub use MAX_OWNER_UPLOAD_BYTES as UPLOAD_BYTES;
pub use MAX_RELEASE_JSON_BYTES as RELEASE_BYTES;
pub use describe_three_largest_files as largest;

pub fn text(bytes: usize) -> String {
    bytes_rounded_up(bytes as u64)
}

pub fn artifact_refused<'a>(files: impl IntoIterator<Item = (&'a str, usize)> + Clone) -> String {
    let total = files.clone().into_iter().map(|(_, bytes)| bytes).sum();
    artifact_refusal(total, files)
}

pub fn release_refused(bytes: usize) -> String {
    release_refusal(bytes as u64)
}

pub fn upload_refused(bytes: usize) -> String {
    owner_upload_refusal(bytes as u64)
}

pub(crate) fn bytes_rounded_up(bytes: u64) -> String {
    if bytes == 1 {
        return "1 byte".to_owned();
    }
    if bytes < 1024 {
        return format!("{bytes} bytes");
    }
    let tenths = u128::from(bytes) * 10;
    let kib = tenths.div_ceil(1024);
    if kib < 10 * 1024 {
        return format!("{}.{} KiB", kib / 10, kib % 10);
    }
    let mib = tenths.div_ceil(MIB as u128);
    format!("{}.{} MiB", mib / 10, mib % 10)
}

pub fn describe_three_largest_files<'a>(
    files: impl IntoIterator<Item = (&'a str, usize)>,
) -> String {
    let mut sorted: Vec<(&str, usize)> = files.into_iter().collect();
    sorted.sort_by_key(|&(path, bytes)| (Reverse(bytes), path));
    let named: Vec<String> = sorted
        .into_iter()
        .take(3)
        .map(|(path, bytes)| format!("{path} ({})", bytes_rounded_up(bytes as u64)))
        .collect();
    match named.as_slice() {
        [] => String::new(),
        [one] => format!("The largest file is {one}."),
        [first, second] => format!("The largest files are {first} and {second}."),
        [first, second, third] => format!("The largest files are {first}, {second} and {third}."),
        _ => unreachable!(),
    }
}

pub(crate) fn check_decoded_artifact(files: &HashMap<String, Vec<u8>>) -> Result<(), String> {
    let total: usize = files.values().map(Vec::len).sum();
    if total <= MAX_DECODED_ARTIFACT_BYTES {
        return Ok(());
    }
    let sizes = files
        .iter()
        .map(|(path, bytes)| (path.as_str(), bytes.len()));
    Err(artifact_refusal(total, sizes))
}

fn artifact_refusal<'a>(total: usize, files: impl IntoIterator<Item = (&'a str, usize)>) -> String {
    let largest = describe_three_largest_files(files);
    format!(
        "dist/ holds {}. A Build Artifact holds at most {} MiB. {largest}",
        bytes_rounded_up(total as u64),
        MAX_DECODED_ARTIFACT_BYTES / MIB
    )
}

pub fn check_release_json_bytes(bytes: u64) -> Result<(), String> {
    if bytes <= MAX_RELEASE_JSON_BYTES as u64 {
        return Ok(());
    }
    Err(release_refusal(bytes))
}

fn release_refusal(bytes: u64) -> String {
    let tenths = (u128::from(bytes) * 10).div_ceil(MB as u128);
    format!(
        "The release is {}.{} MB of JSON. A release holds at most {} MB.",
        tenths / 10,
        tenths % 10,
        MAX_RELEASE_JSON_BYTES / MB
    )
}

pub(crate) fn check_owner_upload_bytes(bytes: u64) -> Result<(), String> {
    if (1..=MAX_OWNER_UPLOAD_BYTES as u64).contains(&bytes) {
        return Ok(());
    }
    Err(owner_upload_refusal(bytes))
}

fn owner_upload_refusal(bytes: u64) -> String {
    format!(
        "The upload is {}. An upload holds 1 byte to {} MiB.",
        bytes_rounded_up(bytes),
        MAX_OWNER_UPLOAD_BYTES / MIB
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;

    #[test]
    fn sizes_and_sentences_match_every_case_the_editor_runs() {
        let file: Value = serde_json::from_str(include_str!("sources-cases.json")).unwrap();
        for case in file["sizes"].as_array().unwrap() {
            assert_eq!(
                bytes_rounded_up(case["bytes"].as_u64().unwrap()),
                case["text"],
                "{case}"
            );
        }
        for case in file["sentences"].as_array().unwrap() {
            let refusal = match case["limit"].as_str().unwrap() {
                "artifact" => {
                    let files = case["files"]
                        .as_object()
                        .unwrap()
                        .iter()
                        .map(|(path, bytes)| {
                            (path.clone(), vec![0; bytes.as_u64().unwrap() as usize])
                        })
                        .collect();
                    check_decoded_artifact(&files)
                }
                "release" => check_release_json_bytes(case["bytes"].as_u64().unwrap()),
                "upload" => check_owner_upload_bytes(case["bytes"].as_u64().unwrap()),
                other => panic!("no limit {other}"),
            };
            assert_eq!(refusal.unwrap_err(), case["sentence"], "{}", case["case"]);
        }
    }

    #[test]
    fn each_limit_accepts_its_exact_maximum() {
        let files = HashMap::from([("index.html".to_owned(), vec![0; MAX_DECODED_ARTIFACT_BYTES])]);
        assert!(check_decoded_artifact(&files).is_ok());
        assert!(check_release_json_bytes(MAX_RELEASE_JSON_BYTES as u64).is_ok());
        assert!(check_owner_upload_bytes(MAX_OWNER_UPLOAD_BYTES as u64).is_ok());
        assert!(check_owner_upload_bytes(1).is_ok());
    }

    #[test]
    fn an_owner_upload_refuses_the_full_unsigned_byte_count() {
        assert_eq!(
            check_owner_upload_bytes(u64::MAX).unwrap_err(),
            "The upload is 17592186044416.0 MiB. An upload holds 1 byte to 32 MiB."
        );
    }
}
