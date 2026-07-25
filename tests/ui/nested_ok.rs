//! Nested JsonView field compiles when the child derives JsonView.

use jshift::JsonView;

#[derive(JsonView)]
struct Child {
    #[json(path = "x")]
    x: u64,
}

#[derive(JsonView)]
struct Parent {
    #[json(path = "child")]
    child: Child,
}

fn main() {
    let p = Parent {
        child: Child { x: 1 },
    };
    let _ = p.to_schema_bytes().unwrap();
}
