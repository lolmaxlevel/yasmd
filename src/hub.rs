use crate::{Manifest, Result, archive, settings};
use std::{
    io::Write,
    os::windows::process::CommandExt,
    process::{Command, Stdio},
};

const STATS: &str = "https://hubcapmanifest.com/api/v1/user/stats";

fn request(url: &str, header: &str, token: &str, timeout: &str) -> Result<Vec<u8>> {
    let mut child = Command::new("curl.exe")
        .creation_flags(0x08000000)
        .args([
            "-q",
            "-sS",
            "--include",
            "--max-time",
            timeout,
            "--max-filesize",
            "33554432",
            "-H",
            "@-",
        ])
        .arg(url)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    let mut stdin = child
        .stdin
        .take()
        .ok_or(tr!("No curl input stream", "Нет входного потока curl"))?;
    writeln!(stdin, "{header}{token}")?;
    drop(stdin);
    let response = child.wait_with_output()?;
    if !response.status.success() {
        return Err(tr!(
            "No response from the service",
            "Не удалось получить ответ сервиса"
        )
        .into());
    }
    Ok(response.stdout)
}

fn split_response(bytes: &[u8]) -> Result<(u16, &str, &[u8])> {
    let mut rest = bytes;
    loop {
        let end = rest
            .windows(4)
            .position(|part| part == b"\r\n\r\n")
            .ok_or(tr!("Missing HTTP headers", "Нет HTTP-заголовков"))?;
        let headers = std::str::from_utf8(&rest[..end])?;
        let status = headers
            .lines()
            .next()
            .and_then(|line| line.split_whitespace().nth(1))
            .ok_or(tr!("Missing HTTP status", "Нет HTTP-статуса"))?
            .parse::<u16>()?;
        rest = &rest[end + 4..];
        if (100..200).contains(&status) || (status == 200 && rest.starts_with(b"HTTP/")) {
            continue;
        }
        return Ok((status, headers, rest));
    }
}

fn remaining_header(headers: &str) -> Option<String> {
    for line in headers.lines() {
        let Some((name, value)) = line.split_once(':') else {
            continue;
        };
        if [
            "x-ratelimit-remaining",
            "ratelimit-remaining",
            "x-rate-limit-remaining",
        ]
        .iter()
        .any(|key| name.eq_ignore_ascii_case(key))
            && let Ok(count) = value.trim().parse::<u64>()
        {
            return Some(tr_format!(
                "Requests remaining · {count}",
                "Осталось запросов по лимиту · {count}"
            ));
        }
    }
    None
}

fn daily_quota(body: &[u8]) -> Option<String> {
    let data: serde_json::Value = serde_json::from_slice(body).ok()?;
    let limit = data["daily_limit"].as_u64()?;
    let used = data["daily_usage"].as_u64()?;
    if limit >= 999999 {
        return Some(tr!("Unlimited daily requests", "Дневной лимит без ограничений").into());
    }
    Some(tr_format!(
        "Remaining today · {} of {limit}",
        "Осталось сегодня · {} из {limit}",
        limit.saturating_sub(used)
    ))
}

fn hubcap_quota(header: &str, token: &str) -> Option<String> {
    let response = request(STATS, header, token, "5").ok()?;
    let (status, _, body) = split_response(&response).ok()?;
    if status != 200 {
        return None;
    }
    daily_quota(body)
}

pub fn fetch(id: u32, source: &str) -> Result<(Manifest, Option<String>)> {
    let (url, header, key) = match source {
        "Hubcap" => (
            "https://hubcapmanifest.com/api/v1/manifest",
            "Authorization: Bearer ",
            "YASMD_HUBCAP",
        ),
        "Ryuu" => (
            "https://generator.ryuu.lol/api/download",
            "X-Auth-Key: ",
            "YASMD_RYUU",
        ),
        _ => return Err(tr!("Unknown source", "Неизвестный источник").into()),
    };
    let token = settings::read(key)?;
    if token.is_empty() {
        return Err(tr_format!(
            "Enter your {source} key in Settings",
            "Укажите ключ {source} во вкладке «Настройки»"
        )
        .into());
    }
    if token.contains(['\r', '\n', '\0']) {
        return Err(tr!("Invalid key", "Некорректный ключ").into());
    }
    let response = request(&format!("{url}/{id}"), header, &token, "45")?;
    let (status, headers, body) = split_response(&response)?;
    if status == 429 {
        return Err(tr_format!(
            "{source} · Request limit reached",
            "{source} · Лимит запросов исчерпан"
        )
        .into());
    }
    if status != 200 {
        return Err(tr_format!(
            "{source} returned HTTP error {status}",
            "{source} вернул ошибку HTTP {status}"
        )
        .into());
    }
    let manifest = archive(body.to_vec())?;
    let quota = if source == "Hubcap" {
        hubcap_quota(header, &token).or_else(|| remaining_header(headers))
    } else {
        remaining_header(headers)
    };
    Ok((manifest, quota))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn counts_daily_usage_without_underflow() {
        assert_eq!(
            daily_quota(br#"{"daily_usage":42,"daily_limit":250}"#).unwrap(),
            "Remaining today · 208 of 250"
        );
        assert_eq!(
            daily_quota(br#"{"daily_usage":51,"daily_limit":50}"#).unwrap(),
            "Remaining today · 0 of 50"
        );
        assert!(daily_quota(br#"{"daily_limit":50}"#).is_none());
    }

    #[test]
    fn separates_binary_manifest_and_reads_optional_headers() {
        let response = b"HTTP/1.1 100 Continue\r\n\r\nHTTP/2 200\r\nX-RateLimit-Remaining: 3\r\n\r\nPK\x00\xff";
        let (status, headers, body) = split_response(response).unwrap();
        assert_eq!(status, 200);
        assert_eq!(body, b"PK\x00\xff");
        assert_eq!(remaining_header(headers).unwrap(), "Requests remaining · 3");
        assert!(remaining_header("HTTP/2 200").is_none());
    }
}
