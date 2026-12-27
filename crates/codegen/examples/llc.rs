//! Compiles one module's text: `llc in.ll out.o [function]`.
#![allow(clippy::unwrap_used)]

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let text = std::fs::read_to_string(&args[1]).unwrap();
    let start = std::time::Instant::now();
    let want = |name: &str| args.get(3).is_none_or(|w| w == name);
    let options = alchemii_codegen::Options {
        target: alchemii_codegen::Target::MacosArm64,
        want: args.get(3).is_some().then_some(&want),
    };
    let out = alchemii_codegen::compile(&text, &options).unwrap();
    let total: u32 = out.compiled.iter().map(|c| c.1).sum();
    let skipped = out.rejected.iter().filter(|r| r.1 != "not asked for");
    println!(
        "{} functions, {total} bytes, {:.2}s",
        out.compiled.len(),
        start.elapsed().as_secs_f32()
    );
    println!("{}", out.counts);
    for (name, why) in skipped.take(40) {
        println!("  {name}: {why}");
    }
    std::fs::write(&args[2], out.object).unwrap();
}
