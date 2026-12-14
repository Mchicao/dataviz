use std::io::{self, Read, Write};
use std::time::Duration;

fn main() {
    let name = std::env::current_exe()
        .ok()
        .and_then(|path| {
            path.file_stem()
                .map(|name| name.to_string_lossy().into_owned())
        })
        .unwrap_or_default();
    let mut input = Vec::new();
    let _ = io::stdin().take(4_194_305).read_to_end(&mut input);
    if name.contains("crash") {
        std::process::exit(7);
    }
    if name.contains("timeout") || name.contains("cancel") {
        std::thread::sleep(Duration::from_secs(30));
        return;
    }
    if name.contains("flood") {
        let mut output = io::stdout().lock();
        for _ in 0..256 {
            if output.write_all(&[b'x'; 65_536]).is_err() {
                return;
            }
        }
        return;
    }
    let reply = br#"{"protocol":1,"status":"ok","columns":["__lookup_0","__lookup_1"],"rows":[{"fact":0,"sources":[0,0],"values":[{"type":"int","value":"999"},{"type":"string","value":"forged"}]}]}"#;
    let _ = io::stdout().write_all(reply);
}
