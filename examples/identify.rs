use std::io::Read;
fn main() -> std::io::Result<()> {
    let path = std::env::args_os()
        .nth(1)
        .ok_or_else(|| std::io::Error::other("Pass the game executable as the first argument"))?;
    let mut header = [0; 4096];
    std::fs::File::open(path)?.read_exact(&mut header)?;
    if !samp_stabilizer::edition::supported(&header) {
        return Err(std::io::Error::other("Unsupported game build"));
    }
    println!("Supported x86 image header. Live RenderWare callbacks are checked at startup.");
    Ok(())
}
