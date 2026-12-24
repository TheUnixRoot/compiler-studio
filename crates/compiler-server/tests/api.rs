//! Integración de la API, sin red.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use axum::body::Body;
use axum::http::{header, Request, StatusCode};
use compiler_core::examples::EXAMPLES;
use http_body_util::BodyExt;
use serde_json::{json, Value};
use tower::ServiceExt;

async fn send(req: Request<Body>) -> (StatusCode, Vec<u8>, String) {
    let res = compiler_server::app().oneshot(req).await.unwrap();
    let status = res.status();
    let mime = res.headers().get(header::CONTENT_TYPE);
    let mime = mime.map_or("", |v| v.to_str().unwrap()).to_owned();
    let body = res.into_body().collect().await.unwrap().to_bytes();
    (status, body.to_vec(), mime)
}

async fn get(path: &str) -> (StatusCode, Value) {
    let (s, b, _) = send(Request::get(path).body(Body::empty()).unwrap()).await;
    (s, serde_json::from_slice(&b).unwrap())
}

async fn post_raw(path: &str, body: String) -> (StatusCode, Value) {
    let req = Request::post(path)
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(body))
        .unwrap();
    let (s, b, _) = send(req).await;
    (s, serde_json::from_slice(&b).unwrap())
}

async fn post(path: &str, source: &str, target: &str, level: u8) -> Value {
    let body = json!({ "source": source, "target": target, "opt_level": level });
    let (s, v) = post_raw(path, body.to_string()).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    v
}

const TARGETS: [&str; 3] = ["rv32im", "mini-mips", "mini-arm"];

#[tokio::test]
async fn salud_destinos_y_ejemplos() {
    let (s, v) = get("/api/health").await;
    assert_eq!((s, v["status"].as_str()), (StatusCode::OK, Some("ok")));
    let (_, v) = get("/api/targets").await;
    let ids: Vec<_> = v["targets"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["id"].clone())
        .collect();
    assert_eq!(ids, TARGETS);
    let (_, v) = get("/api/examples").await;
    assert_eq!(v.as_array().unwrap().len(), 7);
    assert!(v[0]["source"].as_str().unwrap().contains("fn fib"));
}

#[tokio::test]
async fn interfaz_web_incrustada() {
    let (s, b, mime) = send(Request::get("/").body(Body::empty()).unwrap()).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(mime, "text/html; charset=utf-8");
    let html = String::from_utf8(b).unwrap();
    assert!(
        !html.contains("http://") && !html.contains("https://"),
        "sin recursos externos"
    );
    let (s, ..) = send(Request::get("/../Cargo.toml").body(Body::empty()).unwrap()).await;
    assert_eq!(s, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn compila_para_los_tres_destinos() {
    let src = EXAMPLES[3].source;
    for t in TARGETS {
        let v = post("/api/compile", src, t, 2).await;
        assert_eq!(v["ok"], true);
        let asm = v["assembly"].as_str().unwrap();
        assert_eq!(v["line_map"].as_array().unwrap().len(), asm.lines().count());
        assert_eq!(
            v["addresses"].as_array().unwrap().len(),
            asm.lines().count()
        );
        for (text, map) in [
            ("ir_before_opt", "ir_before_map"),
            ("ir_after_opt", "ir_after_map"),
        ] {
            let n = v[text].as_str().unwrap().lines().count();
            assert!(n > 10);
            assert_eq!(v[map].as_array().unwrap().len(), n);
        }
        assert!(v["ast_summary"]["nodes"].as_array().unwrap().len() > 20);
        assert!(!v["borrow_report"]["functions"]
            .as_array()
            .unwrap()
            .is_empty());
        assert!(!v["opt_stats"]["passes"].as_array().unwrap().is_empty());
        let (n, base) = (
            &v["stats"]["instructions"],
            &v["stats"]["baseline_instructions"],
        );
        assert!(n.as_u64() < base.as_u64());
        if t == "rv32im" {
            assert_eq!(v["bram_hex"], Value::Null);
        } else {
            let hex = v["bram_hex"].as_str().unwrap();
            assert_eq!(hex.lines().count() as u64, n.as_u64().unwrap());
            assert!(hex
                .lines()
                .all(|l| l.len() == 8 && u32::from_str_radix(l, 16).is_ok()));
            assert_eq!(v["stats"]["bram_words"], *n);
            assert_eq!(v["stats"]["bram_capacity"], 256);
        }
    }
}

#[tokio::test]
async fn errores_de_borrow_checker() {
    let lab = EXAMPLES[1].source;
    for (line, code) in [
        ("// comision = 5;", "E0384"),
        ("// traspasar(&mut ana, &mut ana, 10);", "E0499"),
        ("// print_i32(ana.saldo);", "E0382"),
    ] {
        assert!(lab.contains(line), "{line}");
        let src = lab.replace(line, line.trim_start_matches("// "));
        for route in ["/api/compile", "/api/run"] {
            let v = post(route, &src, "mini-arm", 1).await;
            assert_eq!(v["ok"], false);
            let d = &v["diagnostics"][0];
            assert_eq!(d["code"], code);
            let expected = lab.lines().position(|l| l.contains(line)).unwrap() + 1;
            assert_eq!(d["span"]["line"], expected);
            assert!(d["hint"].is_string());
            let text = v["rendered"].as_str().unwrap();
            assert!(text.contains(code) && text.contains('^'), "{text}");
        }
    }
}

#[tokio::test]
async fn ejecuta_y_verifica_con_el_oraculo() {
    for e in &EXAMPLES {
        for t in e.targets {
            let v = post("/api/run", e.source, t.id(), 2).await;
            assert_eq!(
                v["oracle_match"],
                true,
                "{} {}: {}",
                e.name,
                t.id(),
                v["oracle"]
            );
            assert!(v["cycles"].as_u64().unwrap() > 0);
            assert_eq!(v["trap"], Value::Null);
            assert!(v["registers"].as_array().unwrap().len() >= 16);
            let screen = e.name.starts_with("07");
            assert_eq!(v["framebuffer_b64"].is_string(), screen);
            if screen {
                // 64 × 64 × 3 bytes.
                assert_eq!(v["framebuffer_b64"].as_str().unwrap().len(), 16384);
                assert_eq!(v["gpio"], json!({ "leds": 0xFFFF, "seven_seg": 4 }));
                assert_eq!(v["frames"], 4);
            }
        }
    }
    let v = post("/api/run", EXAMPLES[0].source, "mini-mips", 2).await;
    assert_eq!(
        (v["return_value"].as_i64(), v["console"].as_str()),
        (Some(6765), Some("6765"))
    );
}

#[tokio::test]
async fn errores_de_ejecucion() {
    let src = "fn f(i: i32) -> i32 {\n    let a = [1, 2];\n    a[i]\n}\nfn main() -> i32 { f(2) }";
    for t in TARGETS {
        let v = post("/api/run", src, t, 1).await;
        assert_eq!(v["ok"], true);
        assert_eq!(v["trap"]["kind"], "index_out_of_bounds");
        assert_eq!(v["trap"]["line"], 3);
        assert_eq!(v["return_value"], Value::Null);
        assert_eq!(v["oracle_match"], true);
        let v = post("/api/run", "fn main() { loop {} }", t, 2).await;
        assert_eq!(v["trap"]["kind"], "step_limit");
        assert_eq!(v["oracle_match"], false);
        assert_eq!(v["oracle"]["status"], "inconclusive");
    }
}

#[tokio::test]
async fn peticiones_no_validas() {
    let ok = "fn main() {}";
    for body in [
        "{".to_owned(),
        "{}".to_owned(),
        json!({ "source": ok, "target": "x86" }).to_string(),
        json!({ "source": ok, "target": "rv32im", "opt_level": 3 }).to_string(),
        json!({ "source": ok, "target": "rv32im", "opt_level": -1 }).to_string(),
        json!({ "source": ok, "target": "rv32im", "otro": 1 }).to_string(),
        json!({ "source": 5, "target": "rv32im" }).to_string(),
    ] {
        let (s, v) = post_raw("/api/compile", body.clone()).await;
        assert_eq!(s, StatusCode::BAD_REQUEST, "{body}");
        assert!(v["error"].is_string());
    }
    // Fuente demasiado largo: lo rechaza el compilador con un diagnóstico.
    let v = post("/api/compile", &" ".repeat(70_000), "rv32im", 0).await;
    assert_eq!(v["ok"], false);
    assert!(v["diagnostics"][0]["hint"].is_string());
    let huge = json!({ "source": " ".repeat(2_000_000), "target": "rv32im" }).to_string();
    assert_eq!(
        post_raw("/api/run", huge).await.0,
        StatusCode::PAYLOAD_TOO_LARGE
    );
    let (s, _) = get("/api/nada").await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    let (s, _) = get("/api/compile").await;
    assert_eq!(s, StatusCode::METHOD_NOT_ALLOWED);
}
