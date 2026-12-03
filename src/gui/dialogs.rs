//! Dosya seçme / kaydetme pencereleri.
//!
//! macOS'ta eşzamanlı (bloklayan) bir dosya penceresi arayüzün olay işleyicisinin
//! içinden açılırsa, pencere açıkken gelen olaylar (pencereye dosya sürüklemek,
//! ekran ölçeğinin değişmesi gibi) olay döngüsüne iç içe girer ve uygulama
//! çöker. Bu yüzden tüm pencereler eşzamansız açılır: macOS'ta ana pencereye
//! bağlı bir sayfa (sheet) olarak, olay döngüsü hiç durmadan. Sonuç her karede
//! yoklanır; pencere kapandığında arayüz yeniden çizdirilir.

use eframe::egui;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll, Wake, Waker};

/// Pencerenin ne için açıldığı
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Purpose {
    OpenVideo,
    SaveExport,
    OutDir,
    FfmpegDir,
    RifeExe,
}

type PathFuture = Pin<Box<dyn Future<Output = Option<Vec<PathBuf>>> + Send>>;

/// Açık (henüz sonuçlanmamış) bir dosya penceresi
pub struct Pending {
    pub purpose: Purpose,
    fut: PathFuture,
}

struct Repaint(egui::Context);

impl Wake for Repaint {
    fn wake(self: Arc<Self>) {
        self.0.request_repaint();
    }
    fn wake_by_ref(self: &Arc<Self>) {
        self.0.request_repaint();
    }
}

impl Pending {
    fn new(purpose: Purpose, fut: PathFuture) -> Self {
        Pending { purpose, fut }
    }

    /// Bloklamadan yoklar: pencere kapandıysa `Some(sonuç)` (iptalde `Some(None)`)
    pub fn poll(&mut self, ctx: &egui::Context) -> Option<Option<Vec<PathBuf>>> {
        let waker = Waker::from(Arc::new(Repaint(ctx.clone())));
        let mut cx = Context::from_waker(&waker);
        match self.fut.as_mut().poll(&mut cx) {
            Poll::Ready(r) => Some(r),
            Poll::Pending => None,
        }
    }
}

fn ready(purpose: Purpose, p: Option<Vec<PathBuf>>) -> Pending {
    Pending::new(purpose, Box::pin(std::future::ready(p)))
}

fn wrap(purpose: Purpose, f: impl Future<Output = Option<rfd::FileHandle>> + Send + 'static) -> Pending {
    Pending::new(purpose, Box::pin(async move { f.await.map(|h| vec![h.path().to_path_buf()]) }))
}

/// Bir ya da birden çok video seçtirir
pub fn open_video(exts: &[&str], last_dir: Option<&Path>) -> Pending {
    // otomatik arayüz testleri için: pencere açmadan bu dosyaları "seç" (':' ile ayrılmış)
    if let Some(p) = std::env::var_os("FRAMEFIX_TEST_PICK") {
        let v: Vec<PathBuf> = p.to_string_lossy().split(':').filter(|s| !s.is_empty()).map(PathBuf::from).collect();
        return ready(Purpose::OpenVideo, Some(v));
    }
    let mut d = rfd::AsyncFileDialog::new().set_title("Video ekle").add_filter("Video", exts);
    if let Some(dir) = last_dir {
        d = d.set_directory(dir);
    }
    let f = d.pick_files();
    Pending::new(
        Purpose::OpenVideo,
        Box::pin(async move { f.await.map(|v| v.into_iter().map(|h| h.path().to_path_buf()).collect()) }),
    )
}

/// Toplu dışa aktarmanın kayıt klasörü
pub fn out_dir(last: Option<&Path>) -> Pending {
    if let Some(p) = std::env::var_os("FRAMEFIX_TEST_OUTDIR") {
        return ready(Purpose::OutDir, Some(vec![PathBuf::from(p)]));
    }
    let mut d = rfd::AsyncFileDialog::new().set_title("Düzeltilmiş videoların kaydedileceği klasör");
    if let Some(dir) = last {
        d = d.set_directory(dir);
    }
    wrap(Purpose::OutDir, d.pick_folder())
}

pub fn save_export(default: &Path, filter_name: &str, ext: &str) -> Pending {
    // otomatik testlerde kaydetme penceresini atla
    if let Some(p) = std::env::var_os("FRAMEFIX_TEST_OUTPUT") {
        return ready(Purpose::SaveExport, Some(vec![PathBuf::from(p)]));
    }
    let mut d = rfd::AsyncFileDialog::new()
        .set_title("Düzeltilmiş videoyu kaydet")
        .set_file_name(default.file_name().map(|s| s.to_string_lossy().to_string()).unwrap_or_default())
        .add_filter(filter_name, &[ext]);
    if let Some(dir) = default.parent() {
        d = d.set_directory(dir);
    }
    wrap(Purpose::SaveExport, d.save_file())
}

pub fn ffmpeg_dir() -> Pending {
    wrap(Purpose::FfmpegDir, rfd::AsyncFileDialog::new().set_title("ffmpeg'in bulunduğu klasör").pick_folder())
}

pub fn rife_exe() -> Pending {
    wrap(Purpose::RifeExe, rfd::AsyncFileDialog::new().set_title("rife-ncnn-vulkan").pick_file())
}
