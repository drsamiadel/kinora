fn main() -> anyhow::Result<()> {
    let src = std::path::PathBuf::from(std::env::args().nth(1).unwrap());
    let d = kinora_media::audio_studio::import_file(&src)?;
    println!("{}", d.path.display());
    Ok(())
}
