# studio-psd

PSD/PSB 읽기. [psd-tools](https://github.com/psd-tools/psd-tools)의 저수준 모듈(`psd_tools.psd`, `psd_tools.compression`)을
필요한 부분만 Rust로 옮겼다. 모듈 이름과 구조는 psd-tools를 따른다.

psd-tools는 MIT 라이선스다. 원문은 [LICENSE-psd-tools](LICENSE-psd-tools)에 있다.

## 옮긴 것

- `header`, `image_resources`(ICC 1039 등은 원본 바이트로), `layer_and_mask`(레이어 레코드, 채널 정보, 마스크 데이터, 채널 데이터),
  `tagged_blocks`(키와 원본 바이트, PSB 8바이트 길이 키, `lsct`, `luni`, `iOpa`), `image_data`(합성 이미지),
  `compression`(raw, RLE, ZIP, ZIP+예측 8/16/32비트, 팽창 비율 상한), `descriptor`(`obj `, `ObAr`을 뺀 값 종류).
- `vector`(벡터 마스크 경로 `vmsk`/`vsms`).
- 채널과 합성 이미지는 `compression::Rows`로 한 행씩 푼다. 통째로 푸는 `decompress`도 남겨 두었다.

## 아직 없는 것

- 라이브 도형 정보(`vogk`), 효과(`lfx2`), 조정 레이어 설정값, 텍스트 엔진 데이터, 스마트 오브젝트 원본.
- 쓰기.
