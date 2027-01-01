//! The platform on top of the database: data models as text files, from a delivered file to
//! reports. The database knows nothing of it. See `docs/platform.md`.
//!
//! Names and messages of the model format are German, as is everything its users read.
#![forbid(unsafe_code)]

mod answers;
mod access;
mod allowed;
mod area;
mod assistant;
mod backup;
mod build;
mod carry;
mod calendar;
mod catalog;
mod changes;
mod check;
mod command;
mod company;
mod connect;
mod convert;
mod csv;
mod database;
mod directory;
mod disk;
mod export;
mod extend;
mod follow;
mod formula;
mod functions;
mod hierarchy;
mod http;
mod impact;
mod kafka;
mod mailbox;
mod mqtt;
mod odata;
mod locks;
mod meaning;
mod metrics;
mod model;
mod need;
mod notify;
mod odbc;
mod openid;
mod period;
mod planning;
mod points;
mod post;
mod postgres;
mod protocol;
mod report;
mod restoring;
mod review;
mod runs;
mod setup;
mod relations;
mod replace;
mod sap;
mod ship;
mod source;
mod spread;
mod steps;
mod stream;
mod structure;
mod suggest;
mod testdata;
mod tls;
mod total;
mod tries;
mod twice;
mod unpack;
mod unused;
mod transport;
mod upload;
mod users;
mod uses;
mod visitors;
mod watch;
mod web;
mod workbook;
mod yaml;

pub use access::{Reach, Rights};
pub use allowed::{Domain, Span};
pub use assistant::Assistant;
pub use build::{Change, Load, compute, store};
pub use check::check;
pub use command::{USAGE, run, run_asking};
pub use database::query;
pub use functions::{Call, run as run_function};
pub use model::{Computed, Field, Function, Hierarchy, Input, Item, Journal, Kind, Limit, Planning, Problem, Project, Report, Role, Sort, Source, Table, Trait, Type, Update, View};
pub use planning::{Actual, Cell, CellUnit, Done, Entry, Mask, NodeLine, Place, Refused, actual, copy_actual, discard, draft, enter, mask, publish, spread, spread_by, take_back};
pub use spread::{Basis, Question};
pub use review::{Reviewer, Said, Step, comment, comments_in, history, refusal, take};
pub use report::{Choice, Pivot, chosen, report, run as run_report, values};
pub use steps::Progress;
pub use source::Look;
pub use suggest::{Suggestion, suggest};
pub use tls::Tls;
pub use locks::{Locks, lock};
pub use users::Users;
/// Sending a model to a server.
pub mod shipping {
    pub use crate::ship::{Client, Files, files, version};
}
pub use web::{Options, serve};
pub use workbook::{Preview, load, preview as preview_file, save};
