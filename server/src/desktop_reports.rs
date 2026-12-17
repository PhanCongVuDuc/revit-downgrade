//! Streaming desktop report intake under `/api/desktop-reports`.
//!
//! Desktop clients upload error reports (`failed` or `does_not_open`) in three steps:
//! 1. `POST /api/desktop-reports` — validate metadata and reserve a staging directory.
//! 2. `PUT /api/desktop-reports/{id}/input|output|log` — stream file bytes directly to disk.
//! 3. `POST /api/desktop-reports/{id}/finish` — commit atomically into the shared `Reports` store
//!    and return a report code plus a one-time `delete_token`.
//! 4. `DELETE /api/desktop-reports/{code}` — delete the report using `X-Delete-Token`.

mod routes;
mod store;

pub use routes::routes;
pub use store::DesktopReportStore;
