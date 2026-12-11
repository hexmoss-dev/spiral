//! Spiral's strings, from its own Fluent catalog: the English built in,
//! a translation read from `locale/<language>/spiral.ftl` in the data
//! folders.

pub use meridian_i18n;

pub static CATALOG: meridian_i18n::Catalog =
    meridian_i18n::Catalog::new("spiral", include_str!("../locale/en-US/spiral.ftl"));

/// [`meridian_i18n::tr!`] from Spiral's catalog.
#[macro_export]
macro_rules! tr {
    ($($message:tt)+) => {
        $crate::i18n::meridian_i18n::tr!(@ $crate::i18n::CATALOG, $($message)+)
    };
}
