use std::fmt;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    TooLarge,
    Truncated,
    Malformed,
    UnsupportedClass,
    UnsupportedModel,
    ModelMismatch,
    Unusable,
    Length,
}

impl fmt::Display for Error {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::TooLarge => "ICC 프로파일이 너무 큼",
            Self::Truncated => "ICC 프로파일이 잘려 있음",
            Self::Malformed => "ICC 프로파일이 깨져 있음",
            Self::UnsupportedClass => "지원하지 않는 ICC 프로파일 종류",
            Self::UnsupportedModel => "지원하지 않는 색 모델",
            Self::ModelMismatch => "픽셀과 ICC 프로파일의 색 모델이 다름",
            Self::Unusable => "ICC 프로파일로 색 변환을 만들 수 없음",
            Self::Length => "픽셀 버퍼 길이가 맞지 않음",
        })
    }
}

impl std::error::Error for Error {}
