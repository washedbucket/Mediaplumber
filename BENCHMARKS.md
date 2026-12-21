# Benchmarks

Compared with: ffmpeg 9.0.

Measured on Windows 11, 12 threads, 32 GB RAM, RTX 4050, with other programs running. Lower is better.

Command line, best of three. Video encoders and decoders use the GPU where Mediaplumber picks it by default (RTX 4050); ffmpeg runs its default software paths.

| case | ours | ffmpeg |
| mp3 decode 120 s | 445 ms, 95 MB | 331 ms, 22 MB |
| aac decode 120 s | 415 ms, 72 MB | 366 ms, 22 MB |
| opus decode 120 s | 418 ms, 72 MB | 397 ms, 22 MB |
| vorbis decode 120 s | 327 ms, 95 MB | 355 ms, 22 MB |
| flac decode 120 s | 281 ms, 95 MB | 187 ms, 22 MB |
| wav to mp3 120 s | 498 ms, 98 MB | 731 ms, 22 MB |
| wav to aac 120 s | 3852 ms, 129 MB | 1673 ms, 23 MB |
| wav to opus 120 s | 688 ms, 96 MB | 739 ms, 22 MB |
| wav to flac 120 s | 182 ms, 97 MB | 154 ms, 28 MB |
| h264 decode 720p 5 s | 527 ms, 138 MB | 240 ms, 87 MB |
| hevc decode 720p 5 s | 420 ms, 139 MB | 250 ms, 80 MB |
| vp8 decode 720p 5 s | 829 ms, 216 MB | 285 ms, 61 MB |
| vp9 decode 720p 5 s | 576 ms, 190 MB | 438 ms, 55 MB |
| av1 decode 720p 5 s | 511 ms, 133 MB | 263 ms, 63 MB |
| h264 encode 360p 3 s | 372 ms, 64 MB | 244 ms, 108 MB |
| hevc encode 360p 3 s | 449 ms, 155 MB | 713 ms, 243 MB |
| vp8 encode 360p 3 s | 456 ms, 64 MB | 1002 ms, 36 MB |
| vp9 encode 360p 3 s | 1301 ms, 121 MB | 3153 ms, 87 MB |
| av1 encode 360p 3 s | 338 ms, 154 MB | 490 ms, 266 MB |
| png to jpg 4K | 153 ms, 54 MB | 249 ms, 80 MB |
| png to webp 4K | 197 ms, 74 MB | 1728 ms, 249 MB |
| png to gif 4K | 405 ms, 70 MB | 266 ms, 53 MB |
| png to bmp 4K | 209 ms, 85 MB | 245 ms, 69 MB |
| jpg to png 4K | 161 ms, 101 MB | 216 ms, 79 MB |
| webp to png 4K | 331 ms, 74 MB | 203 ms, 78 MB |
| gif to png 4K | 174 ms, 109 MB | 218 ms, 94 MB |
