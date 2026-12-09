use std::{
    fs::{self, File},
    io::{self, Read, Write},
    path::{Path, PathBuf},
    time::Duration,
};

use bzip2::read::BzDecoder;
use sha2::{Digest, Sha256};
use tempfile::NamedTempFile;

use crate::pipeline::Cancellation;

const BASE: &str = "https://github.com/k2-fsa/sherpa-onnx/releases/download";

pub(crate) struct Model {
    pub file: &'static str,
    url: &'static str,
    sha256: &'static str,
    max_bytes: u64,
    archive: Option<(&'static str, &'static str)>,
}

pub(crate) const VAD: Model = Model {
    file: "silero_vad.onnx",
    url: "/asr-models/silero_vad.onnx",
    sha256: "9e2449e1087496d8d4caba907f23e0bd3f78d91fa552479bb9c23ac09cbb1fd6",
    max_bytes: 643_854,
    archive: None,
};

pub(crate) const WHISPER: Model = Model {
    file: "ggml-base.bin",
    url: "https://huggingface.co/ggerganov/whisper.cpp/resolve/5359861c739e955e79d9a303bcbc70fb988958b1/ggml-base.bin",
    sha256: "60ed5bc3dd14eea856493d334349b405782ddcaf0028d4b5df4088345fba2efe",
    max_bytes: 147_951_465,
    archive: None,
};

pub(crate) const SEGMENTATION: Model = Model {
    file: "pyannote-segmentation-3.0.onnx",
    url: "/speaker-segmentation-models/sherpa-onnx-pyannote-segmentation-3-0.tar.bz2",
    sha256: "220ad67ca923bef2fa91f2390c786097bf305bceb5e261d4af67b38e938e1079",
    max_bytes: 6_958_444,
    archive: Some((
        "24615ee884c897d9d2ba09bb4d30da6bb1b15e685065962db5b02e76e4996488",
        "sherpa-onnx-pyannote-segmentation-3-0/model.onnx",
    )),
};

pub(crate) const EMBEDDING: Model = Model {
    file: "3dspeaker_speech_eres2net_base_sv_zh-cn_3dspeaker_16k.onnx",
    url: "/speaker-recongition-models/3dspeaker_speech_eres2net_base_sv_zh-cn_3dspeaker_16k.onnx",
    sha256: "f1ee61be04000b50392a63442e5dd9feaea7e81dddd494d3647cf1c3d88a1498",
    max_bytes: 39_593_762,
    archive: None,
};

impl Model {
    pub fn ensure(&self, directory: &Path, cancel: &Cancellation) -> io::Result<PathBuf> {
        cancel.check()?;
        fs::create_dir_all(directory)?;
        let destination = directory.join(self.file);
        if let Ok(mut file) = File::open(&destination)
            && checked_copy(
                &mut file,
                &mut io::sink(),
                self.sha256,
                self.max_bytes,
                cancel,
            )
            .is_ok()
        {
            return Ok(destination);
        }

        let tls = ureq::tls::TlsConfig::builder()
            .root_certs(ureq::tls::RootCerts::PlatformVerifier)
            .build();
        let agent: ureq::Agent = ureq::Agent::config_builder()
            .tls_config(tls)
            .timeout_connect(Some(Duration::from_secs(12)))
            .timeout_recv_response(Some(Duration::from_secs(20)))
            .timeout_recv_body(Some(Duration::from_secs(300)))
            .build()
            .into();
        for attempt in 1..=3 {
            cancel.check()?;
            match self.download(&agent, &destination, cancel) {
                Ok(()) => return Ok(destination),
                Err(error) if error.kind() == io::ErrorKind::Interrupted => return Err(error),
                Err(error) if attempt == 3 => {
                    return Err(io::Error::other(format!(
                        "下载或校验模型 {} 失败：{error}",
                        self.file
                    )));
                }
                Err(_) => {
                    for _ in 0..attempt * 10 {
                        cancel.check()?;
                        std::thread::sleep(Duration::from_millis(100));
                    }
                }
            }
        }
        unreachable!();
    }

    fn download(
        &self,
        agent: &ureq::Agent,
        destination: &Path,
        cancel: &Cancellation,
    ) -> io::Result<()> {
        let url = if self.url.starts_with('/') {
            format!("{BASE}{}", self.url)
        } else {
            self.url.into()
        };
        let response = agent.get(&url).call().map_err(io::Error::other)?;
        let mut body = response.into_body().into_reader();
        let directory = destination
            .parent()
            .ok_or_else(|| io::Error::other("缺少模型目录"))?;
        let mut model = NamedTempFile::new_in(directory)?;
        match self.archive {
            Some((hash, entry_name)) => {
                let mut archive_file = tempfile::tempfile_in(directory)?;
                checked_copy(&mut body, &mut archive_file, hash, self.max_bytes, cancel)?;
                use io::Seek;
                archive_file.rewind()?;
                let mut archive = tar::Archive::new(BzDecoder::new(archive_file));
                let mut found = false;
                for entry in archive.entries()? {
                    let mut entry = entry?;
                    if entry.header().entry_type().is_file()
                        && entry.path()? == Path::new(entry_name)
                    {
                        checked_copy(&mut entry, &mut model, self.sha256, self.max_bytes, cancel)?;
                        found = true;
                        break;
                    }
                }
                if !found {
                    return Err(io::Error::other("模型压缩包缺少指定文件"));
                }
            }
            None => checked_copy(&mut body, &mut model, self.sha256, self.max_bytes, cancel)?,
        }
        model.as_file().sync_all()?;
        cancel.check()?;
        model.persist(destination)?;
        File::open(directory)?.sync_all()
    }
}

fn checked_copy(
    reader: &mut impl Read,
    writer: &mut impl Write,
    expected: &str,
    max_bytes: u64,
    cancel: &Cancellation,
) -> io::Result<()> {
    let mut buffer = [0; 64 * 1024];
    let mut bytes = 0;
    let mut hasher = Sha256::new();
    loop {
        cancel.check()?;
        let count = reader.read(&mut buffer)?;
        if count == 0 {
            break;
        }
        bytes += count as u64;
        if bytes > max_bytes {
            return Err(io::Error::other("模型文件超过预期大小"));
        }
        hasher.update(&buffer[..count]);
        writer.write_all(&buffer[..count])?;
    }
    if format!("{:x}", hasher.finalize()) != expected {
        return Err(io::Error::other("模型 SHA-256 校验失败"));
    }
    Ok(())
}
