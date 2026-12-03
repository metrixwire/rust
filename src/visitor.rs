//! Who sent a request, as far as the request itself says: client IP, user agent,
//! language, referrer and whatever location / connection hints a CDN or browser
//! attached. Nothing is parsed here — the collector turns this into device,
//! browser, location and network and drops the IP. Collected automatically;
//! `METRIXWIRE_VISITOR=off` disables it.

use serde_json::{json, Map, Value};

fn clip(v: Option<String>, max: usize) -> Option<String> {
    let t = v?.trim().to_string();
    if t.is_empty() {
        None
    } else {
        Some(t.chars().take(max).collect())
    }
}

fn unquote(v: Option<String>) -> Option<String> {
    clip(v.map(|s| s.replace('"', "")), 64)
}

fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() {
            if let Some(h) = std::str::from_utf8(&b[i + 1..i + 3])
                .ok()
                .and_then(|h| u8::from_str_radix(h, 16).ok())
            {
                out.push(h);
                i += 3;
                continue;
            }
        }
        out.push(if b[i] == b'+' { b' ' } else { b[i] });
        i += 1;
    }
    String::from_utf8(out).unwrap_or_else(|_| s.to_string())
}

/// `get` reads a request header by lower-case name.
pub(crate) fn from_headers(
    get: impl Fn(&str) -> Option<String>,
    remote: Option<String>,
    http_version: Option<&str>,
    secure: Option<bool>,
) -> Option<Value> {
    let g = |name: &str| clip(get(name), 512);
    let first = |names: &[&str]| names.iter().find_map(|n| g(n));
    let num = |v: Option<String>| v.and_then(|s| s.trim().parse::<f64>().ok());

    let ip = first(&[
        "cf-connecting-ip",
        "true-client-ip",
        "x-real-ip",
        "fly-client-ip",
        "fastly-client-ip",
        "x-client-ip",
    ])
    .or_else(|| g("x-forwarded-for"))
    .or(remote)
    .map(|s| {
        s.split(',')
            .next()
            .unwrap_or("")
            .trim()
            .chars()
            .take(64)
            .collect::<String>()
    })
    .filter(|s| !s.is_empty());
    let ua = g("user-agent");
    if ip.is_none() && ua.is_none() {
        return None;
    }

    let mut v = Map::new();
    let mut put = |k: &str, val: Option<Value>| {
        if let Some(val) = val {
            v.insert(k.to_string(), val);
        }
    };
    put("ip", ip.map(Value::from));
    put("ua", ua.map(Value::from));
    put("acceptLanguage", clip(get("accept-language"), 200).map(Value::from));
    put("referer", g("referer").map(Value::from));
    let proto_https = g("x-forwarded-proto").map(|p| p.split(',').next().unwrap_or("").trim() == "https");
    put("secure", secure.filter(|s| *s).or(proto_https).map(Value::from));
    put("httpVersion", http_version.map(Value::from));
    put("dnt", (g("dnt").as_deref() == Some("1")).then_some(Value::Bool(true)));
    put(
        "saveData",
        (g("save-data").as_deref() == Some("on")).then_some(Value::Bool(true)),
    );
    put(
        "country",
        first(&[
            "cf-ipcountry",
            "cloudfront-viewer-country",
            "x-vercel-ip-country",
            "x-country-code",
            "x-appengine-country",
        ])
        .map(Value::from),
    );
    put(
        "region",
        first(&[
            "cf-region",
            "cloudfront-viewer-country-region-name",
            "x-vercel-ip-country-region",
            "x-appengine-region",
        ])
        .map(|s| Value::from(percent_decode(&s))),
    );
    put(
        "city",
        first(&[
            "cf-ipcity",
            "cloudfront-viewer-city",
            "x-vercel-ip-city",
            "x-appengine-city",
        ])
        .map(|s| Value::from(percent_decode(&s))),
    );
    put(
        "timezone",
        first(&["cf-timezone", "cloudfront-viewer-time-zone", "x-vercel-ip-timezone"]).map(Value::from),
    );
    put(
        "latitude",
        num(first(&[
            "cf-iplatitude",
            "cloudfront-viewer-latitude",
            "x-vercel-ip-latitude",
        ]))
        .map(|f| json!(f)),
    );
    put(
        "longitude",
        num(first(&[
            "cf-iplongitude",
            "cloudfront-viewer-longitude",
            "x-vercel-ip-longitude",
        ]))
        .map(|f| json!(f)),
    );

    let mut conn = Map::new();
    if let Some(t) = g("ect") {
        conn.insert("type".into(), t.into());
    }
    if let Some(d) = num(g("downlink")) {
        conn.insert("downlink".into(), json!(d));
    }
    if let Some(r) = num(g("rtt")) {
        conn.insert("rtt".into(), json!(r));
    }
    if !conn.is_empty() {
        v.insert("connection".into(), Value::Object(conn));
    }

    let mut hints = Map::new();
    if let Some(m) = unquote(get("sec-ch-ua-model")) {
        hints.insert("model".into(), m.into());
    }
    if let Some(p) = unquote(get("sec-ch-ua-platform")) {
        hints.insert("platform".into(), p.into());
    }
    if let Some(p) = unquote(get("sec-ch-ua-platform-version")) {
        hints.insert("platformVersion".into(), p.into());
    }
    match g("sec-ch-ua-mobile").as_deref() {
        Some("?1") => {
            hints.insert("mobile".into(), true.into());
        }
        Some("?0") => {
            hints.insert("mobile".into(), false.into());
        }
        _ => {}
    }
    if !hints.is_empty() {
        v.insert("hints".into(), Value::Object(hints));
    }
    Some(Value::Object(v))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn collects_ip_ua_and_hints() {
        let get = |n: &str| match n {
            "user-agent" => Some("Mozilla/5.0 Test".to_string()),
            "x-forwarded-for" => Some("1.2.3.4, 10.0.0.1".to_string()),
            "cf-ipcity" => Some("S%C3%A3o%20Paulo".to_string()),
            "sec-ch-ua-mobile" => Some("?1".to_string()),
            _ => None,
        };
        let v = from_headers(get, Some("9.9.9.9".into()), Some("1.1"), None).unwrap();
        assert_eq!(v["ip"], "1.2.3.4");
        assert_eq!(v["city"], "São Paulo");
        assert_eq!(v["hints"]["mobile"], true);
        assert_eq!(v["httpVersion"], "1.1");
    }

    #[test]
    fn nothing_to_say_is_none() {
        assert!(from_headers(|_| None, None, None, None).is_none());
    }
}
