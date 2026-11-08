fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args_os().skip(1);
    let input = args.next().ok_or("missing input")?;
    let output = args.next().ok_or("missing output")?;
    let manifest = args.next().ok_or("missing manifest")?;
    let text = std::fs::read_to_string(input)?;
    std::fs::write(output, &text)?;
    std::fs::write(manifest, text.len().to_string())?;
    Ok(())
}
