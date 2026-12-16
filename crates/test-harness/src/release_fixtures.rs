mod archive;

pub use archive::{ArchiveVariant, FixtureArchive, build_fixture_archive};
mod source;
pub use source::{
    CollectionPage, FIXTURE_CA, FixtureReleaseSource, Hold, RecordedRequest, ReleaseRow,
    RequestKind, SourceResponse,
};

mod proxy;
pub use proxy::FixtureConnectProxy;
