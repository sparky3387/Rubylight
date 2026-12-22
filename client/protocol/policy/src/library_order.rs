//! The order Home, All games and a PC's own list show games in, the same on desktop and Android
//! (`com.limelight.console.LibraryOrder` through a JSON call). A PC sends each game's title, when it
//! was last played and how long it was played; this says which comes first.

use std::cmp::Reverse;

use serde::{Deserialize, Serialize};

/// What the library is sorted by.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SortKey {
    #[default]
    Title,
    LastPlayed,
    Playtime,
    /// The order the host sent the games in (e.g. ranked suggestions).
    HostOrder,
}

/// Which way: ascending is A to Z, oldest first and least played first.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Direction {
    #[default]
    Ascending,
    Descending,
}

/// What the order reads of one game.
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
pub struct Facts {
    pub title: String,
    /// Seconds since the epoch, `0` for never played, `None` when no PC says.
    #[serde(default)]
    pub last_played: Option<u64>,
    /// Minutes, `0` for never played, `None` when no PC says.
    #[serde(default)]
    pub playtime_minutes: Option<u64>,
    /// 0-based position in the host's library response, `None` when unknown.
    #[serde(default)]
    pub host_order: Option<u64>,
}

/// The places of `games` in the order `key` and `direction` give. A game no PC says anything about
/// counts as never played, so it sits with them; equal games go by title, A to Z, then by place.
pub fn order(games: &[Facts], key: SortKey, direction: Direction) -> Vec<usize> {
    let mut places: Vec<_> = (0..games.len()).collect();
    sort_items(
        &mut places,
        key,
        direction,
        |i| games[i].title.to_lowercase(),
        |i| match key {
            SortKey::LastPlayed => games[i].last_played,
            SortKey::Playtime => games[i].playtime_minutes,
            SortKey::HostOrder => games[i].host_order,
            SortKey::Title => None,
        },
    );
    places
}

/// Sort places or borrowed entries directly. Compute only the requested metric, once per
/// item, and keep titles ascending on numeric ties even for descending lists.
pub(crate) fn sort_items<T: Copy, K: Ord>(
    items: &mut [T],
    key: SortKey,
    direction: Direction,
    title: impl Fn(T) -> K,
    metric: impl Fn(T) -> Option<u64>,
) {
    let missing = if key == SortKey::HostOrder {
        u64::MAX
    } else {
        0
    };
    let value = |item| metric(item).unwrap_or(missing);
    match (key, direction) {
        (SortKey::Title, Direction::Ascending) => items.sort_by_cached_key(|&item| title(item)),
        (SortKey::Title, Direction::Descending) => {
            items.sort_by_cached_key(|&item| Reverse(title(item)))
        }
        (_, Direction::Ascending) => items.sort_by_cached_key(|&item| (value(item), title(item))),
        (_, Direction::Descending) => {
            items.sort_by_cached_key(|&item| (Reverse(value(item)), title(item)))
        }
    }
}

/// The places of one PC's own list of apps, given in the PC's order, under the sort chosen for Home.
/// Title, A to Z, is the choice nobody made yet: the list stays as the PC arranged it. Host order
/// keeps the PC's order (ascending) or flips it (descending). Any other choice sorts it as [`order`]
/// does. Play time chosen while this PC says none for any app goes by title, as Home does while no
/// PC sends any.
pub fn pc_order(apps: &[Facts], key: SortKey, direction: Direction) -> Vec<usize> {
    let key = if key == SortKey::Playtime && apps.iter().all(|app| app.playtime_minutes.is_none()) {
        SortKey::Title
    } else {
        key
    };
    if key == SortKey::HostOrder {
        if apps.iter().any(|app| app.host_order.is_some()) {
            return order(apps, key, direction);
        }
        return match direction {
            Direction::Ascending => (0..apps.len()).collect(),
            Direction::Descending => (0..apps.len()).rev().collect(),
        };
    }
    if key == SortKey::Title && direction == Direction::Ascending {
        return (0..apps.len()).collect();
    }
    order(apps, key, direction)
}

/// The one JSON call Android's app reaches this through.
pub mod json {
    use super::*;
    use serde_json::{Value, json};

    /// Which list is ordered: the library of every PC, or one PC's own list ([`pc_order`]).
    #[derive(Clone, Copy, Default, Deserialize)]
    #[serde(rename_all = "snake_case")]
    enum List {
        #[default]
        Library,
        Pc,
    }

    #[derive(Deserialize)]
    struct Request {
        #[serde(default)]
        key: SortKey,
        #[serde(default)]
        direction: Direction,
        #[serde(default)]
        list: List,
        /// Each game, in the order of the list.
        games: Vec<Facts>,
    }

    /// `{"key": "title" | "last_played" | "playtime", "direction": "ascending" | "descending", "list":
    /// "library" | "pc", "games": [{"title": t, "last_played": s | null, "playtime_minutes": m | null},
    /// ...]}` answers `{"ok": {"order": [place, ...]}}`, or `{"error": "invalid", "detail": why}`.
    pub fn call(request: &str) -> String {
        let answer: Value = match serde_json::from_str::<Request>(request) {
            Ok(request) => {
                let places = match request.list {
                    List::Library => order(&request.games, request.key, request.direction),
                    List::Pc => pc_order(&request.games, request.key, request.direction),
                };
                json!({"ok": {"order": places}})
            }
            Err(error) => json!({"error": "invalid", "detail": error.to_string()}),
        };
        answer.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn game(title: &str, last_played: Option<u64>, playtime_minutes: Option<u64>) -> Facts {
        Facts {
            title: title.to_owned(),
            last_played,
            playtime_minutes,
            host_order: None,
        }
    }

    fn ranked(title: &str, host_order: Option<u64>) -> Facts {
        Facts {
            title: title.to_owned(),
            last_played: None,
            playtime_minutes: None,
            host_order,
        }
    }

    fn games() -> Vec<Facts> {
        vec![
            game("hades", Some(300), Some(40)),
            game("Celeste", Some(0), Some(0)),
            game("Balatro", Some(900), Some(600)),
            game("Desktop", None, None),
            game("Apex", Some(300), Some(40)),
        ]
    }

    #[test]
    fn title_ignores_capitals_both_ways() {
        assert_eq!(
            order(&games(), SortKey::Title, Direction::Ascending),
            [4, 2, 1, 3, 0]
        );
        assert_eq!(
            order(&games(), SortKey::Title, Direction::Descending),
            [0, 3, 1, 2, 4]
        );
    }

    #[test]
    fn last_played_puts_never_and_unknown_together_and_ties_go_by_title() {
        assert_eq!(
            order(&games(), SortKey::LastPlayed, Direction::Descending),
            [2, 4, 0, 1, 3]
        );
        assert_eq!(
            order(&games(), SortKey::LastPlayed, Direction::Ascending),
            [1, 3, 4, 0, 2]
        );
    }

    #[test]
    fn playtime_sorts_like_last_played() {
        assert_eq!(
            order(&games(), SortKey::Playtime, Direction::Descending),
            [2, 4, 0, 1, 3]
        );
        assert_eq!(
            order(&games(), SortKey::Playtime, Direction::Ascending),
            [1, 3, 4, 0, 2]
        );
    }

    #[test]
    fn equal_titles_keep_their_places() {
        let same = [game("A", None, None), game("a", None, None)];
        assert_eq!(order(&same, SortKey::Title, Direction::Descending), [0, 1]);
        assert!(order(&[], SortKey::Playtime, Direction::Ascending).is_empty());
    }

    #[test]
    fn a_pcs_list_keeps_its_order_until_a_sort_is_chosen() {
        assert_eq!(
            pc_order(&games(), SortKey::Title, Direction::Ascending),
            [0, 1, 2, 3, 4],
            "as the PC arranged it"
        );
        assert_eq!(
            pc_order(&games(), SortKey::Title, Direction::Descending),
            [0, 3, 1, 2, 4]
        );
        assert_eq!(
            pc_order(&games(), SortKey::LastPlayed, Direction::Descending),
            [2, 4, 0, 1, 3]
        );
        assert_eq!(
            pc_order(&games(), SortKey::Playtime, Direction::Descending),
            [2, 4, 0, 1, 3]
        );
    }

    #[test]
    fn a_pcs_list_without_play_times_goes_by_title_under_play_time() {
        let untimed = [game("b", Some(5), None), game("A", Some(9), None)];
        assert_eq!(
            pc_order(&untimed, SortKey::Playtime, Direction::Ascending),
            [0, 1],
            "title, A to Z: the PC's order"
        );
        assert_eq!(
            pc_order(&untimed, SortKey::Playtime, Direction::Descending),
            [0, 1],
            "title, Z to A"
        );
        assert_eq!(
            pc_order(&untimed, SortKey::LastPlayed, Direction::Descending),
            [1, 0]
        );
    }

    #[test]
    fn the_json_call_orders_a_pcs_list_when_asked() {
        let kept: serde_json::Value = serde_json::from_str(&json::call(
            r#"{"list":"pc","games":[{"title":"b"},{"title":"A"}]}"#,
        ))
        .unwrap();
        assert_eq!(kept, serde_json::json!({"ok":{"order":[0,1]}}));
        let sorted: serde_json::Value = serde_json::from_str(&json::call(
            r#"{"list":"pc","key":"last_played","direction":"descending","games":[{"title":"b"},{"title":"A","last_played":4}]}"#,
        ))
        .unwrap();
        assert_eq!(sorted, serde_json::json!({"ok":{"order":[1,0]}}));
    }

    #[test]
    fn the_json_call_answers_defaults_and_refuses() {
        let answer: serde_json::Value = serde_json::from_str(&json::call(
            r#"{"key":"last_played","direction":"descending","games":[{"title":"B","last_played":5},{"title":"A","last_played":null}]}"#,
        ))
        .unwrap();
        assert_eq!(answer, serde_json::json!({"ok":{"order":[0,1]}}));
        let defaults: serde_json::Value =
            serde_json::from_str(&json::call(r#"{"games":[{"title":"b"},{"title":"A"}]}"#))
                .unwrap();
        assert_eq!(
            defaults,
            serde_json::json!({"ok":{"order":[1,0]}}),
            "title, ascending"
        );
        let refused: serde_json::Value =
            serde_json::from_str(&json::call(r#"{"key":"size","games":[]}"#)).unwrap();
        assert_eq!(refused["error"], "invalid");
    }

    #[test]
    fn host_order_keeps_ranking_flips_on_descending_and_breaks_ties_by_title() {
        let items = [
            ranked("Alpha", Some(2)),
            ranked("Zeta", Some(0)),
            ranked("Beta", Some(0)),
            ranked("Unknown", None),
            ranked("Gamma", Some(1)),
        ];
        assert_eq!(
            order(&items, SortKey::HostOrder, Direction::Ascending),
            [2, 1, 4, 0, 3]
        );
        assert_eq!(
            order(&items, SortKey::HostOrder, Direction::Descending),
            [3, 0, 4, 2, 1]
        );
    }

    #[test]
    fn a_pcs_list_respects_host_order_both_ways() {
        assert_eq!(
            pc_order(&games(), SortKey::HostOrder, Direction::Ascending),
            [0, 1, 2, 3, 4]
        );
        assert_eq!(
            pc_order(&games(), SortKey::HostOrder, Direction::Descending),
            [4, 3, 2, 1, 0]
        );
    }
}
