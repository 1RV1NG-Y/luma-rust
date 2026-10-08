use luma_rust::{imaging, model::Photo};
use std::time::Instant;
fn measure(label: &str, mut action: impl FnMut()) {
    let start = Instant::now();
    for _ in 0..3 {
        action();
    }
    println!(
        "{label}: {:.1} ms/image",
        start.elapsed().as_secs_f64() * 1000. / 3.
    );
}
fn main() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("camera.jpg");
    let pixels = image::RgbImage::from_fn(6000, 4000, |x, y| {
        image::Rgb([(x % 251) as u8, (y % 251) as u8, ((x + y) % 251) as u8])
    });
    let jpeg = turbojpeg::compress(
        turbojpeg::Image {
            pixels: pixels.as_raw().as_slice(),
            width: 6000,
            height: 4000,
            pitch: 18000,
            format: turbojpeg::PixelFormat::RGB,
        },
        90,
        turbojpeg::Subsamp::Sub2x2,
    )
    .unwrap();
    std::fs::write(&path, jpeg.as_ref()).unwrap();
    drop(pixels);
    let mut photo = Photo {
        id: "benchmark".into(),
        path: path.clone(),
        name: "camera".into(),
        width: 6000,
        height: 4000,
        file_size: std::fs::metadata(&path).unwrap().len(),
        modified_ns: 1,
        favorite: false,
        missing: false,
        rating: 0,
    };
    measure("previous full JPEG decode + thumbnail", || {
        std::hint::black_box(image::open(&path).unwrap().thumbnail(384, 384).to_rgba8());
    });
    measure("new cold thumbnail + disk cache + GPU preparation", || {
        photo.modified_ns += 1;
        std::hint::black_box(imaging::prepare(
            imaging::thumbnail(&photo, &dir.path().join("cache")).unwrap(),
        ));
    });
    measure("new cached thumbnail + GPU preparation", || {
        std::hint::black_box(imaging::prepare(
            imaging::thumbnail(&photo, &dir.path().join("cache")).unwrap(),
        ));
    });
    measure("previous full JPEG decode + viewer preview", || {
        std::hint::black_box(
            image::open(&path)
                .unwrap()
                .resize(4096, 4096, image::imageops::FilterType::Triangle)
                .to_rgba8(),
        );
    });
    measure("new viewer preview + GPU preparation", || {
        std::hint::black_box(imaging::prepare(imaging::preview(&path).unwrap()));
    });
}
