# Mediaplumber

[English](#mediaplumber) · [Türkçe](#türkçe) · [Español](#español) · [Русский](#русский) · [中文](#中文) · [日本語](#日本語)

A multimedia framework in Rust, in the spirit of FFmpeg. It uses no FFmpeg, no C libraries and no outside media crates.

## Formats

| Kind | Read | Write |
| :-- | :-- | :-- |
| Video | H.264, HEVC, VP8, VP9, AV1, Motion JPEG | AV1; VP8 (key frames); H.264 (intra frames); H.264, HEVC and AV1 on a GPU |
| Audio | MP1, MP2, MP3, AAC-LC, ALAC, Vorbis, Opus, FLAC, ADPCM, G.711, PCM | MP1, MP2, MP3, AAC-LC, ALAC, Vorbis, Opus, FLAC, ADPCM, G.711, PCM |
| Containers | MP4/MOV, Matroska/WebM, AVI, Ogg, WAV, AIFF, CAF, IVF, Y4M, raw H.264 and HEVC | MP4/M4A, Matroska/WebM, AVI, Ogg, WAV, AIFF, CAF, IVF, Y4M |

GPU paths: NVIDIA (NVDEC, NVENC), VA-API, Vulkan Video, Windows Media Foundation and VideoToolbox. Which codecs a GPU path covers depends on the hardware and driver.

Still images (PNG, JPEG, GIF, WebP, BMP, TIFF, TGA, ICO, QOI, PNM and farbfeld) are read and written through `image info` and `image convert`, using `rasterkit` from [Libs](https://github.com/washedbucket/extras).

## Programs and downloads

`rust-media-framework`, a command line tool to inspect, convert, decode and encode files.

Built for Windows, macOS, Linux, FreeBSD, NetBSD and OpenBSD. Releases: <https://github.com/washedbucket/Mediaplumber/releases>. Website: <https://cascade-rs.com>.

The full description is in [media-framework/README.md](media-framework/README.md). The source is the documentation: every file starts with a comment that says what it does.

License: BSD 3-Clause, see [LICENSE.md](LICENSE.md).

---

## Türkçe

### Mediaplumber

FFmpeg'den esinlenilmiş, Rust ile yazılmış bir çoklu ortam çatısı. FFmpeg, C kütüphaneleri veya dış medya crate'leri kullanmaz.

### Biçimler

| Tür | Okuma | Yazma |
| :-- | :-- | :-- |
| Video | H.264, HEVC, VP8, VP9, AV1, Motion JPEG | AV1; VP8 (anahtar kareler); H.264 (intra kareler); GPU üzerinde H.264, HEVC ve AV1 |
| Ses | MP1, MP2, MP3, AAC-LC, ALAC, Vorbis, Opus, FLAC, ADPCM, G.711, PCM | MP1, MP2, MP3, AAC-LC, ALAC, Vorbis, Opus, FLAC, ADPCM, G.711, PCM |
| Konteynerler | MP4/MOV, Matroska/WebM, AVI, Ogg, WAV, AIFF, CAF, IVF, Y4M, ham H.264 ve HEVC | MP4/M4A, Matroska/WebM, AVI, Ogg, WAV, AIFF, CAF, IVF, Y4M |

GPU yolları: NVIDIA (NVDEC, NVENC), VA-API, Vulkan Video, Windows Media Foundation ve VideoToolbox. Bir GPU yolunun hangi kodekleri kapsadığı donanıma ve sürücüye bağlıdır.

Durağan görüntüler (PNG, JPEG, GIF, WebP, BMP, TIFF, TGA, ICO, QOI, PNM ve farbfeld), [Libs](https://github.com/washedbucket/extras) içindeki `rasterkit` kullanılarak `image info` ve `image convert` ile okunur ve yazılır.

### Programlar ve indirmeler

`rust-media-framework`: dosyaları incelemek, dönüştürmek, çözmek ve kodlamak için bir komut satırı aracı.

Windows, macOS, Linux, FreeBSD, NetBSD ve OpenBSD için derlenir. Sürümler: <https://github.com/washedbucket/Mediaplumber/releases>. Web sitesi: <https://cascade-rs.com>.

Tam açıklama [media-framework/README.md](media-framework/README.md) dosyasındadır. Kaynak kod belgelendirmedir: her dosya ne yaptığını anlatan bir yorumla başlar.

Lisans: BSD 3-Clause, bkz. [LICENSE.md](LICENSE.md).

---

## Español

### Mediaplumber

Un framework multimedia en Rust, inspirado en FFmpeg. No usa FFmpeg, ni bibliotecas en C, ni crates externos de medios.

### Formatos

| Tipo | Lectura | Escritura |
| :-- | :-- | :-- |
| Vídeo | H.264, HEVC, VP8, VP9, AV1, Motion JPEG | AV1; VP8 (fotogramas clave); H.264 (fotogramas intra); H.264, HEVC y AV1 en una GPU |
| Audio | MP1, MP2, MP3, AAC-LC, ALAC, Vorbis, Opus, FLAC, ADPCM, G.711, PCM | MP1, MP2, MP3, AAC-LC, ALAC, Vorbis, Opus, FLAC, ADPCM, G.711, PCM |
| Contenedores | MP4/MOV, Matroska/WebM, AVI, Ogg, WAV, AIFF, CAF, IVF, Y4M, H.264 y HEVC sin contenedor | MP4/M4A, Matroska/WebM, AVI, Ogg, WAV, AIFF, CAF, IVF, Y4M |

Rutas por GPU: NVIDIA (NVDEC, NVENC), VA-API, Vulkan Video, Windows Media Foundation y VideoToolbox. Qué códecs cubre cada ruta de GPU depende del hardware y del controlador.

Las imágenes fijas (PNG, JPEG, GIF, WebP, BMP, TIFF, TGA, ICO, QOI, PNM y farbfeld) se leen y escriben con `image info` e `image convert`, usando `rasterkit` de [Libs](https://github.com/washedbucket/extras).

### Programas y descargas

`rust-media-framework`, una herramienta de línea de comandos para inspeccionar, convertir, decodificar y codificar archivos.

Compilado para Windows, macOS, Linux, FreeBSD, NetBSD y OpenBSD. Versiones: <https://github.com/washedbucket/Mediaplumber/releases>. Sitio web: <https://cascade-rs.com>.

La descripción completa está en [media-framework/README.md](media-framework/README.md). El código fuente es la documentación: cada archivo empieza con un comentario que explica lo que hace.

Licencia: BSD 3-Clause, véase [LICENSE.md](LICENSE.md).

---

## Русский

### Mediaplumber

Мультимедийный фреймворк на Rust в духе FFmpeg. Он не использует FFmpeg, C-библиотеки и сторонние медиа-крейты.

### Форматы

| Тип | Чтение | Запись |
| :-- | :-- | :-- |
| Видео | H.264, HEVC, VP8, VP9, AV1, Motion JPEG | AV1; VP8 (ключевые кадры); H.264 (внутрикадровое кодирование); H.264, HEVC и AV1 на GPU |
| Аудио | MP1, MP2, MP3, AAC-LC, ALAC, Vorbis, Opus, FLAC, ADPCM, G.711, PCM | MP1, MP2, MP3, AAC-LC, ALAC, Vorbis, Opus, FLAC, ADPCM, G.711, PCM |
| Контейнеры | MP4/MOV, Matroska/WebM, AVI, Ogg, WAV, AIFF, CAF, IVF, Y4M, сырой H.264 и HEVC | MP4/M4A, Matroska/WebM, AVI, Ogg, WAV, AIFF, CAF, IVF, Y4M |

Пути через GPU: NVIDIA (NVDEC, NVENC), VA-API, Vulkan Video, Windows Media Foundation и VideoToolbox. Какие кодеки покрывает каждый путь через GPU, зависит от оборудования и драйвера.

Статичные изображения (PNG, JPEG, GIF, WebP, BMP, TIFF, TGA, ICO, QOI, PNM и farbfeld) читаются и записываются через `image info` и `image convert` с использованием `rasterkit` из [Libs](https://github.com/washedbucket/extras).

### Программы и загрузки

`rust-media-framework` — инструмент командной строки для просмотра, конвертации, декодирования и кодирования файлов.

Собирается для Windows, macOS, Linux, FreeBSD, NetBSD и OpenBSD. Релизы: <https://github.com/washedbucket/Mediaplumber/releases>. Сайт: <https://cascade-rs.com>.

Полное описание находится в [media-framework/README.md](media-framework/README.md). Исходный код является документацией: каждый файл начинается с комментария, который объясняет, что он делает.

Лицензия: BSD 3-Clause, см. [LICENSE.md](LICENSE.md).

---

## 中文

### Mediaplumber

一个用 Rust 编写的多媒体框架，设计理念类似 FFmpeg。它不使用 FFmpeg、C 库或任何外部媒体 crate。

### 格式

| 类型 | 读取 | 写入 |
| :-- | :-- | :-- |
| 视频 | H.264、HEVC、VP8、VP9、AV1、Motion JPEG | AV1；VP8（关键帧）；H.264（帧内帧）；GPU 上的 H.264、HEVC 和 AV1 |
| 音频 | MP1、MP2、MP3、AAC-LC、ALAC、Vorbis、Opus、FLAC、ADPCM、G.711、PCM | MP1、MP2、MP3、AAC-LC、ALAC、Vorbis、Opus、FLAC、ADPCM、G.711、PCM |
| 容器 | MP4/MOV、Matroska/WebM、AVI、Ogg、WAV、AIFF、CAF、IVF、Y4M、裸 H.264 和 HEVC | MP4/M4A、Matroska/WebM、AVI、Ogg、WAV、AIFF、CAF、IVF、Y4M |

GPU 路径：NVIDIA（NVDEC、NVENC）、VA-API、Vulkan Video、Windows Media Foundation 和 VideoToolbox。每条 GPU 路径支持哪些编解码器，取决于硬件和驱动程序。

静态图像（PNG、JPEG、GIF、WebP、BMP、TIFF、TGA、ICO、QOI、PNM 和 farbfeld）通过 `image info` 和 `image convert` 读写，使用 [Libs](https://github.com/washedbucket/extras) 中的 `rasterkit`。

### 程序与下载

`rust-media-framework`：用于检查、转换、解码和编码文件的命令行工具。

支持 Windows、macOS、Linux、FreeBSD、NetBSD 和 OpenBSD。发布版本：<https://github.com/washedbucket/Mediaplumber/releases>。网站：<https://cascade-rs.com>。

完整说明见 [media-framework/README.md](media-framework/README.md)。源代码即文档：每个文件开头都有一段注释，说明该文件的用途。

许可证：BSD 3-Clause，见 [LICENSE.md](LICENSE.md)。

---

## 日本語

### Mediaplumber

FFmpeg に着想を得た、Rust による マルチメディアフレームワークです。FFmpeg も、C ライブラリも、外部のメディア用クレートも使用していません。

### フォーマット

| 種類 | 読み込み | 書き出し |
| :-- | :-- | :-- |
| 動画 | H.264、HEVC、VP8、VP9、AV1、Motion JPEG | AV1、VP8（キーフレーム）、H.264（イントラフレーム）、GPU 上の H.264・HEVC・AV1 |
| 音声 | MP1、MP2、MP3、AAC-LC、ALAC、Vorbis、Opus、FLAC、ADPCM、G.711、PCM | MP1、MP2、MP3、AAC-LC、ALAC、Vorbis、Opus、FLAC、ADPCM、G.711、PCM |
| コンテナー | MP4/MOV、Matroska/WebM、AVI、Ogg、WAV、AIFF、CAF、IVF、Y4M、生の H.264 と HEVC | MP4/M4A、Matroska/WebM、AVI、Ogg、WAV、AIFF、CAF、IVF、Y4M |

GPU のパス：NVIDIA（NVDEC、NVENC）、VA-API、Vulkan Video、Windows Media Foundation、VideoToolbox。各 GPU パスがどのコーデックに対応するかは、ハードウェアとドライバーによって異なります。

静止画（PNG、JPEG、GIF、WebP、BMP、TIFF、TGA、ICO、QOI、PNM、farbfeld）は、`image info` と `image convert` を通じて、[Libs](https://github.com/washedbucket/extras) の `rasterkit` を使って読み書きします。

### プログラムとダウンロード

`rust-media-framework`：ファイルの確認、変換、デコード、エンコードを行うコマンドラインツールです。

Windows、macOS、Linux、FreeBSD、NetBSD、OpenBSD 向けにビルドできます。リリース：<https://github.com/washedbucket/Mediaplumber/releases>。ウェブサイト：<https://cascade-rs.com>。

詳しい説明は [media-framework/README.md](media-framework/README.md) にあります。ソースコードがそのままドキュメントです。すべてのファイルは、そのファイルの役割を説明するコメントで始まります。

ライセンス：BSD 3-Clause。詳細は [LICENSE.md](LICENSE.md) を参照してください。
