//! Nested field type without JsonView must fail at compile time.

use jshift::JsonView;

struct NotAView {
    x: u64,
}

#[derive(JsonView)]
struct Parent {
    #[json(path = "child")]
    child: NotAView,
}

fn main() {}
