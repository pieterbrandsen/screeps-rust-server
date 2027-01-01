//! `krebs` with a small bot of its own, called `example`. Run it as `krebs`: `native-bot serve --config krebs.json`, with
//! `"runner": {"nativeBots": {"<username>": "example"}}` in the settings.

mod bot;

fn main() {
    server::run([server::runtime::NativeBotKind::new("example", bot::ExampleBot::default)]);
}
