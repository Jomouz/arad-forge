use arad_forge::core::archive::npk::NpkArchive;
use arad_forge::core::media::ImagePackLibrary;
use std::path::Path;

fn main() {
    let arg = std::env::args().nth(1).expect("client root");
    let root = Path::new(&arg);
    let lib = ImagePackLibrary::open(root).expect("ImagePacks2");
    match lib.decode_img_frame("Character/Swordman/sm_body.img", 1, true) {
        Ok(r) => println!(
            "IMG OK {:?} frames={} frame=1 {}x{} rgba_crc={:08x}",
            r.version,
            r.total_frames,
            r.image.width,
            r.image.height,
            crc32fast::hash(&r.image.rgba)
        ),
        Err(e) => println!("IMG ERROR {e}"),
    }
    let npk = NpkArchive::open(&root.join("SoundPacks/sounds_char_fighter.NPK")).unwrap();
    let path = "sounds/char/fighter/ft_1punch.wav";
    println!(
        "SOUND entries={} lookup={} bytes={}",
        npk.entries.len(),
        path,
        npk.read_by_path(path).len()
    );
}
