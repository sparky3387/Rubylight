//! Session guest DTOs (implemented in `nightjar_policy::http`).

pub use nightjar_policy::http::{
    FEATURE_GUEST_INVITES, FEATURE_SESSION_GUESTS, GUEST_CONTROLLER, GUEST_KEYBOARD_MOUSE,
    GUEST_PERMISSIONS, GUEST_VIEW, GUESTS_POLL_MS, GuestAction, GuestRequest, INVITED_JOINS_ONLY,
    InviteCreate, InviteCreated, SessionGuest, SessionGuests, guest_ended, join_refused,
};
