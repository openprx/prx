//! Real SQLite mailbox/store tests. The only injected component is the clock.
include!("mailbox/delivery_and_ordering.rs");
include!("mailbox/routing_and_workers.rs");
include!("mailbox/fencing_and_errors.rs");
include!("mailbox/pending_erase.rs");
