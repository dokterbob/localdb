//! [`auth_store_contract_cases!`]: the compact form of a contract-case
//! registration, for modules whose cases need no per-case test name of
//! their own.

/// Expand to a `mod $module` holding one
/// `#[tokio::test(flavor = "multi_thread", worker_threads = 4)]` per listed
/// case, each running `$crate::auth::contract::$module::$case` against a
/// fresh store from `$factory` — the same shape, and the same store-vs-guard
/// drop ordering, as every case [`auth_store_contract_tests!`] spells out by
/// hand. The generated tests are named `$module::$case`.
///
/// [`auth_store_contract_tests!`]: crate::auth_store_contract_tests
#[doc(hidden)]
#[macro_export]
macro_rules! auth_store_contract_cases {
    ($factory:expr, $module:ident: $($case:ident),+ $(,)?) => {
        mod $module {
            #[allow(unused_imports)]
            use super::*;
            $(
                #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
                async fn $case() {
                    let (store, _guard) = ($factory)().await;
                    $crate::auth::contract::$module::$case(store).await;
                }
            )+
        }
    };
}
