use std::env;
use std::fs;
use std::path::PathBuf;

use kui::icon_compiler::compile_svg_icon;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = env::args().collect();
    let Some(input) = args.get(1) else {
        eprintln!("usage: kui-iconc <input.svg> [--name name] [--out output.json]");
        std::process::exit(2);
    };

    let name = option_value(&args, "--name")
        .map(ToOwned::to_owned)
        .unwrap_or_else(|| default_name(input));
    let svg = fs::read_to_string(input)?;
    let compiled = compile_svg_icon(&name, &svg)?;
    let json = compiled.to_json_pretty()?;

    if let Some(output) = option_value(&args, "--out") {
        fs::write(output, json)?;
    } else {
        println!("{json}");
    }

    Ok(())
}

fn option_value<'a>(args: &'a [String], flag: &str) -> Option<&'a str> {
    args.windows(2)
        .find(|window| window[0] == flag)
        .map(|window| window[1].as_str())
}

fn default_name(input: &str) -> String {
    PathBuf::from(input)
        .file_stem()
        .and_then(|stem| stem.to_str())
        .unwrap_or("icon")
        .to_string()
}
