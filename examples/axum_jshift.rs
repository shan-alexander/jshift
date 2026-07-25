//! Minimal axum integration: body → `JsonView` without `serde_json::Value`.
//!
//! ```sh
//! cargo run --example axum_jshift --features "axum,derive"
//! # then: curl -s -H 'content-type: application/json' \
//! #   -d '{"email":"A@B.C","role":"admin","trace":1}' http://127.0.0.1:3000/users
//! # open response keeps "trace"
//! ```

use axum::{
    routing::{get, post},
    Router,
};
use jshift::{JshiftDoc, JshiftJson, JsonDoc, JsonView, TypedDoc};

#[derive(Debug, JsonView)]
struct CreateUser {
    #[json(path = "email")]
    email: String,
    #[json(path = "role", default)]
    role: String,
}

/// Open round-trip: return the extractor so retained raw body is open-written.
async fn create_user(mut req: JshiftJson<CreateUser>) -> JshiftJson<CreateUser> {
    req.value.email = req.value.email.to_ascii_lowercase();
    req
}

/// Closed card: invent a response with no request body attached.
async fn mint_user() -> JshiftJson<CreateUser> {
    JshiftJson::closed(CreateUser {
        email: "mint@example.com".into(),
        role: "guest".into(),
    })
}

async fn echo_doc(JshiftDoc(doc): JshiftDoc) -> JshiftDoc {
    let mut doc = doc;
    if doc.contains("ping").unwrap_or(false) {
        let _ = doc.mutate().upsert("pong", &true);
    }
    JshiftDoc(doc)
}

async fn health() -> &'static str {
    "ok"
}

#[tokio::main(flavor = "current_thread")]
async fn main() {
    let app = Router::new()
        .route("/health", get(health))
        .route("/users", post(create_user))
        .route("/mint", post(mint_user))
        .route("/echo", post(echo_doc));

    let listener = tokio::net::TcpListener::bind("127.0.0.1:3000")
        .await
        .expect("bind");
    println!("jshift axum example on http://127.0.0.1:3000");
    println!("  POST /users  → JshiftJson open round-trip (unknowns kept)");
    println!("  POST /mint   → JshiftJson closed schema card");
    println!("  POST /echo   → JshiftDoc (TypedDoc)");
    axum::serve(listener, app).await.expect("serve");
}

#[allow(dead_code)]
fn _typecheck_doc() {
    let _ = TypedDoc::from_slice(br#"{"a":1}"#);
}
