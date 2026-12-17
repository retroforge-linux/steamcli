//! A game's library art: the portrait, header, hero and logo Steam's client shows, as URLs on
//! Valve's CDN.
//!
//! Two sources, as Steam's client has them. App info (`common/library_assets_full`,
//! `common/header_image`) names every image of a game whose art Valve moved into hashed folders, and
//! the header of every game, listed or not. The store (`StoreBrowse.GetItems`) names the portrait,
//! header and hero of every game it sells, including the `portrait.png` Valve made for old games,
//! whose app info has no library art at all; it has no logo. The store's answer wins where it has
//! one, app info fills the rest.
//!
//! A game with no library hero (Fable Anniversary, 288470: no `library_hero` in app info or the
//! store, none under the fixed name on the CDN) has a `common/store_screenshot` instead: the
//! screenshot Steam's client shows behind its page. It stands in as the hero.

use super::AppInfo;
use crate::Result;
use net::Connection;
use proto::*;
use serde::Serialize;
use std::collections::HashMap;

/// Where Valve serves store and library images: `<CDN>steam/apps/<appid>/<file>`.
pub const CDN: &str = "https://shared.akamai.steamstatic.com/store_item_assets/";
/// App ids per `StoreBrowse.GetItems` call.
const BATCH: usize = 100;
/// The language asked for. Images are per language and English has every one.
const LANGUAGE: &str = "english";
/// The store answers for a country; this one when the logon named none.
const DEFAULT_COUNTRY: &str = "US";
/// What the store's `asset_url_format` has where a file name goes.
const FILENAME: &str = "${FILENAME}";

/// URLs of a game's art; empty when neither source has that image.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Art {
    /// The portrait capsule of Steam's library grid (600x900, some 300x450).
    pub portrait: String,
    /// The store header (460x215).
    pub header: String,
    /// The wide image behind a game's page (1920x620).
    pub hero: String,
    /// The game's logo, transparent, drawn over the hero.
    pub logo: String,
}

impl Art {
    /// `self`, with each image `other` has replacing this one's.
    fn overlaid_with(self, other: Art) -> Art {
        let pick = |mine: String, theirs: String| if theirs.is_empty() { mine } else { theirs };
        Art {
            portrait: pick(self.portrait, other.portrait),
            header: pick(self.header, other.header),
            hero: pick(self.hero, other.hero),
            logo: pick(self.logo, other.logo),
        }
    }
}

/// The art app info names, from the `common` section of app `app_id`.
pub(crate) fn from_app_info(app_id: u32, common: &vdf::Obj) -> Art {
    let image = |asset: &str| {
        common
            .path(&["library_assets_full", asset, "image"])
            .and_then(localized)
            .map(|file| app_url(app_id, file))
            .unwrap_or_default()
    };
    Art {
        portrait: image("library_capsule"),
        header: common
            .obj("header_image")
            .and_then(localized)
            .map(|file| app_url(app_id, file))
            .unwrap_or_default(),
        hero: Some(image("library_hero"))
            .filter(|h| !h.is_empty())
            .or_else(|| {
                common
                    .str("store_screenshot")
                    .filter(|f| !f.is_empty())
                    .map(|f| app_url(app_id, f))
            })
            .unwrap_or_default(),
        logo: image("library_logo"),
    }
}

/// A `{ "<language>" "<file>" }` section's English file, else its first.
fn localized(o: &vdf::Obj) -> Option<&str> {
    o.str(LANGUAGE)
        .or_else(|| o.iter().find_map(|(_, v)| v.as_str()))
        .filter(|f| !f.is_empty())
}

/// `<CDN>steam/apps/<app_id>/<file>`, or "" for a file name that is not a plain relative path.
fn app_url(app_id: u32, file: &str) -> String {
    checked(format!("{CDN}steam/apps/{app_id}/{file}"))
}

/// The URL, or "" when what Steam sent made it more than a path under [`CDN`] (with a query).
fn checked(url: String) -> String {
    let rest = &url[CDN.len()..];
    let plain = rest
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || "/._-?=&%".contains(c));
    // No empty or `..` folder: the file stays under the app's folder.
    let path = rest.split('?').next().unwrap_or_default();
    if plain && !path.split('/').any(|part| part.is_empty() || part == "..") {
        url
    } else {
        String::new()
    }
}

/// The art the store names in an item's assets.
fn from_store(assets: &store_item::Assets) -> Art {
    let format = assets.asset_url_format();
    let url = |file: &str| {
        if file.is_empty() || !format.contains(FILENAME) {
            return String::new();
        }
        checked(format!("{CDN}{}", format.replace(FILENAME, file)))
    };
    Art {
        portrait: url(assets.library_capsule()),
        header: url(assets.header()),
        hero: url(assets.library_hero()),
        logo: String::new(),
    }
}

/// The store's art for each app id it answered for: its own assets, without a sale's overrides.
fn store_art(resp: &CStoreBrowseGetItemsResponse) -> HashMap<u32, Art> {
    resp.store_items
        .iter()
        .filter(|item| item.appid() != 0)
        .filter_map(|item| {
            let assets = item
                .assets_without_overrides
                .as_ref()
                .or(item.assets.as_ref())?;
            Some((item.appid(), from_store(assets)))
        })
        .collect()
}

/// `StoreBrowse.GetItems` for `ids` in `country`, in batches.
async fn ask_store(conn: &Connection, country: &str, ids: &[u32]) -> Result<HashMap<u32, Art>> {
    let country = if country.is_empty() {
        DEFAULT_COUNTRY
    } else {
        country
    };
    let mut art = HashMap::new();
    for batch in ids.chunks(BATCH) {
        let req = CStoreBrowseGetItemsRequest {
            ids: batch
                .iter()
                .map(|&appid| StoreItemId {
                    appid: Some(appid),
                    ..Default::default()
                })
                .collect(),
            context: Some(StoreBrowseContext {
                language: Some(LANGUAGE.into()),
                country_code: Some(country.into()),
                ..Default::default()
            }),
            data_request: Some(StoreBrowseItemDataRequest {
                include_assets: Some(true),
                include_assets_without_overrides: Some(true),
                include_best_purchase_option: Some(false),
            }),
        };
        let resp: CStoreBrowseGetItemsResponse = conn.call("StoreBrowse.GetItems#1", &req).await?;
        art.extend(store_art(&resp));
    }
    Ok(art)
}

/// Lay the store's art over each app's own (from its app info). When the store cannot be asked,
/// the apps keep what app info gave, and the reason goes to the log: art is not worth failing a
/// listing for.
pub(crate) async fn add_store_art(conn: &Connection, country: &str, apps: &mut [AppInfo]) {
    let ids: Vec<u32> = apps.iter().map(|a| a.app_id).collect();
    if ids.is_empty() {
        return;
    }
    match ask_store(conn, country, &ids).await {
        Ok(mut store) => {
            for app in apps.iter_mut() {
                if let Some(theirs) = store.remove(&app.app_id) {
                    app.art = std::mem::take(&mut app.art).overlaid_with(theirs);
                }
            }
        }
        Err(e) => tracing::warn!("store art not fetched, app info's kept: {e}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn common(text: &str) -> vdf::Obj {
        vdf::parse(&format!(r#""common" {{ {text} }}"#))
            .unwrap()
            .obj("common")
            .unwrap()
            .clone()
    }

    const PEAK: &str = r#"
        "header_image" { "english" "31bac6/header.jpg" }
        "library_assets_full"
        {
            "library_capsule" { "image" { "english" "480bd8/library_600x900.jpg" }
                                "image2x" { "english" "480bd8/library_600x900_2x.jpg" } }
            "library_hero" { "image2x" { "english" "d75184/library_hero_2x.jpg" }
                             "image" { "english" "d75184/library_hero.jpg" } }
            "library_logo" { "image" { "french" "7df31d/logo_fr.png" } "logo_position" { "pinned_position" "BottomLeft" } }
        }"#;

    #[test]
    fn app_info_names_hashed_art_and_the_header() {
        let art = from_app_info(3527290, &common(PEAK));
        let base = format!("{CDN}steam/apps/3527290/");
        assert_eq!(art.portrait, format!("{base}480bd8/library_600x900.jpg"));
        assert_eq!(art.header, format!("{base}31bac6/header.jpg"));
        assert_eq!(art.hero, format!("{base}d75184/library_hero.jpg"));
        // No English logo: the first language there is.
        assert_eq!(art.logo, format!("{base}7df31d/logo_fr.png"));
    }

    /// An old game's app info: a header, no library art.
    #[test]
    fn app_info_of_an_old_game_has_only_its_header() {
        let art = from_app_info(
            220900,
            &common(r#""header_image" { "english" "header.jpg" }"#),
        );
        assert_eq!(art.header, format!("{CDN}steam/apps/220900/header.jpg"));
        assert_eq!((art.portrait, art.hero, art.logo), Default::default());
        assert_eq!(from_app_info(480, &common("")), Art::default());
    }

    /// Fable Anniversary (288470), as its app info is (anonymous PICS, 2026-12-17): a portrait and
    /// a header, no hero or logo anywhere, a store screenshot.
    #[test]
    fn a_game_without_a_hero_shows_its_store_screenshot() {
        let fable = r#""header_image" { "english" "header.jpg" }
            "library_assets" { "library_capsule" "en" }
            "library_assets_full" { "library_capsule" { "image" { "english" "library_600x900.jpg" }
                                                        "image2x" { "english" "library_600x900_2x.jpg" } } }
            "store_screenshot" "ss_5bbac59718c99529bfa8b79364b8bf89268228da.jpg""#;
        let art = from_app_info(288470, &common(fable));
        let base = format!("{CDN}steam/apps/288470/");
        assert_eq!(art.portrait, format!("{base}library_600x900.jpg"));
        assert_eq!(art.header, format!("{base}header.jpg"));
        assert_eq!(
            art.hero,
            format!("{base}ss_5bbac59718c99529bfa8b79364b8bf89268228da.jpg")
        );
        assert_eq!(art.logo, "");
        // A real hero wins over the screenshot.
        let both = r#""library_assets_full" { "library_hero" { "image" { "english" "h/library_hero.jpg" } } }
            "store_screenshot" "ss_1.jpg""#;
        assert_eq!(
            from_app_info(288470, &common(both)).hero,
            format!("{base}h/library_hero.jpg")
        );
    }

    #[test]
    fn names_that_leave_the_app_folder_are_dropped() {
        for bad in [
            "../440/header.jpg",
            "/etc/passwd",
            "a b.jpg",
            "x\"y",
            "https://evil/x.jpg",
        ] {
            let text = format!(
                r#""header_image" {{ "english" "{}" }}"#,
                bad.replace('"', "\\\"")
            );
            assert_eq!(from_app_info(1, &common(&text)).header, "", "{bad}");
        }
    }

    fn assets(format: &str, capsule: &str) -> store_item::Assets {
        store_item::Assets {
            asset_url_format: Some(format.into()),
            library_capsule: Some(capsule.into()),
            header: Some("header.jpg".into()),
            library_hero: Some("hero/library_hero.jpg".into()),
            ..Default::default()
        }
    }

    #[test]
    fn store_names_portrait_header_and_hero() {
        let art = from_store(&assets(
            "steam/apps/220900/${FILENAME}?t=1513875024",
            "portrait.png",
        ));
        let base = format!("{CDN}steam/apps/220900/");
        assert_eq!(art.portrait, format!("{base}portrait.png?t=1513875024"));
        assert_eq!(art.header, format!("{base}header.jpg?t=1513875024"));
        assert_eq!(
            art.hero,
            format!("{base}hero/library_hero.jpg?t=1513875024")
        );
        assert_eq!(art.logo, "");
        assert_eq!(
            from_store(&assets("steam/apps/1/no-placeholder", "p.png")),
            Art::default()
        );
    }

    #[test]
    fn store_art_prefers_assets_without_a_sales_overrides() {
        let resp = CStoreBrowseGetItemsResponse {
            store_items: vec![
                StoreItem {
                    appid: Some(10),
                    assets: Some(assets("steam/apps/10/${FILENAME}", "sale.jpg")),
                    assets_without_overrides: Some(assets("steam/apps/10/${FILENAME}", "own.jpg")),
                    ..Default::default()
                },
                StoreItem {
                    appid: Some(20),
                    assets: Some(assets("steam/apps/20/${FILENAME}", "only.jpg")),
                    ..Default::default()
                },
                // Not sold (anymore, or in this country): no app id, no assets.
                StoreItem {
                    id: Some(30),
                    success: Some(15),
                    ..Default::default()
                },
            ],
        };
        let art = store_art(&resp);
        assert_eq!(art.len(), 2);
        assert!(art[&10].portrait.ends_with("/10/own.jpg"));
        assert!(art[&20].portrait.ends_with("/20/only.jpg"));
    }

    #[test]
    fn the_stores_images_win_and_app_info_fills_the_rest() {
        let mine = from_app_info(3527290, &common(PEAK));
        let theirs = Art {
            portrait: "store-portrait".into(),
            ..Default::default()
        };
        let merged = mine.clone().overlaid_with(theirs);
        assert_eq!(merged.portrait, "store-portrait");
        assert_eq!(
            (merged.header, merged.hero, merged.logo),
            (mine.header, mine.hero, mine.logo)
        );
    }
}
