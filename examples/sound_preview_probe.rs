use arad_forge::service::sound::SoundLibrary;
use std::path::Path;
fn main() {
    let mut args = std::env::args().skip(1);
    let source = args.next().expect("client root or Script.pvf");
    let lib = SoundLibrary::open(Path::new(&source)).expect("client sound library");
    for id in args {
        let paths = lib.database.resolve(&id, 42).expect("resolve ID");
        let stages = lib.decode(&id, 42).expect("decode sound");
        println!("{id}: {paths:?}");
        for (i, stage) in stages.iter().enumerate() {
            for audio in stage {
                println!(
                    " stage={i} {:?} {} Hz {} channels {:.3}s samples={}",
                    audio.format,
                    audio.sample_rate,
                    audio.channels,
                    audio.duration_seconds(),
                    audio.samples.len()
                );
            }
        }
    }
}
