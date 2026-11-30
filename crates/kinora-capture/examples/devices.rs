fn main() {
    println!("mics: {:#?}", kinora_capture::audio::list_mics());
    println!("cameras: {:#?}", kinora_capture::camera::list_cameras());
}
