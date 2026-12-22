//! Tokens: shared by all instances and found by address.
use std::collections::HashSet;

use diesel::{ExpressionMethods, QueryDsl};
use diesel_async::{AsyncPgConnection, RunQueryDsl};
use tracing::warn;
use tycho_common::{models::token::Token, storage::StorageError, Bytes};

use crate::postgres::{
    instance::gateway::PostgresGatewayNew, orm::NewToken, schema::token, storage_error_from_diesel,
};

impl PostgresGatewayNew {
    /// Stores the tokens that are not stored yet. A stored token with the same address keeps its
    /// row: the first writer of a token wins.
    pub(crate) async fn insert_tokens(
        &self,
        tokens: &[Token],
        conn: &mut AsyncPgConnection,
    ) -> Result<(), StorageError> {
        let rows = tokens
            .iter()
            .map(NewToken::from_token)
            .collect::<Result<Vec<_>, _>>()?;
        for chunk in rows.chunks(NewToken::MAX_BATCH_SIZE) {
            diesel::insert_into(token::table)
                .values(chunk)
                .on_conflict(token::address)
                .do_nothing()
                .execute(conn)
                .await
                .map_err(|err| storage_error_from_diesel(err, "Token", "batch", None))?;
        }
        Ok(())
    }

    /// Sets the symbol, decimals, tax, gas and quality of the stored tokens, found by address. The
    /// tokens that are not stored are skipped, with one warning that lists them.
    pub(crate) async fn update_tokens(
        &self,
        tokens: &[Token],
        conn: &mut AsyncPgConnection,
    ) -> Result<(), StorageError> {
        let stored = stored_addresses(tokens.iter().map(|t| &t.address), conn).await?;
        let (known, unknown): (Vec<&Token>, Vec<&Token>) = tokens
            .iter()
            .partition(|t| stored.contains(&t.address));
        if !unknown.is_empty() {
            let missing: Vec<String> = unknown
                .iter()
                .map(|t| t.address.to_string())
                .collect();
            warn!(
                missing_count = missing.len(),
                ?missing,
                "Skipped the update of tokens that are not stored"
            );
        }
        for new in known {
            let row = NewToken::from_token(new).map_err(|err| {
                StorageError::DecodeError(format!("token {}: {err}", new.address))
            })?;
            diesel::update(token::table.filter(token::address.eq(&row.address)))
                .set(&row)
                .execute(conn)
                .await
                .map_err(|err| {
                    storage_error_from_diesel(err, "Token", &row.address.to_string(), None)
                })?;
        }
        Ok(())
    }
}

/// Fails with `NotFound` for the first of `addresses` that is not a stored token.
///
/// Instance rows refer to tokens by address, with no foreign key, so a writer checks them first.
pub(super) async fn check_tokens_stored(
    addresses: &[&Bytes],
    conn: &mut AsyncPgConnection,
) -> Result<(), StorageError> {
    let stored = stored_addresses(addresses.iter().copied(), conn).await?;
    if let Some(missing) = addresses
        .iter()
        .find(|address| !stored.contains(**address))
    {
        return Err(StorageError::NotFound("Token".to_string(), missing.to_string()));
    }
    Ok(())
}

/// The addresses among `addresses` that are stored tokens.
async fn stored_addresses(
    addresses: impl IntoIterator<Item = &Bytes>,
    conn: &mut AsyncPgConnection,
) -> Result<HashSet<Bytes>, StorageError> {
    let unique: HashSet<&Bytes> = addresses.into_iter().collect();
    Ok(token::table
        .filter(token::address.eq_any(&unique))
        .select(token::address)
        .load::<Bytes>(conn)
        .await
        .map_err(|err| storage_error_from_diesel(err, "Token", "batch", None))?
        .into_iter()
        .collect())
}

#[cfg(test)]
mod tests {
    use diesel::prelude::*;
    use diesel_async::{AsyncPgConnection, RunQueryDsl};
    use tycho_common::{
        models::{token::Token, Chain},
        Bytes,
    };

    use crate::postgres::{
        instance::gateway::PostgresGatewayNew, orm, schema::token,
        testing::instance_test_connection,
    };

    async fn setup() -> (AsyncPgConnection, PostgresGatewayNew) {
        let mut conn = instance_test_connection().await;
        let gateway = PostgresGatewayNew::from_connection(&mut conn).await;
        (conn, gateway)
    }

    fn address() -> Bytes {
        Bytes::from("0x00000000000000000000000000000000000000a1")
    }

    fn new_token(symbol: &str) -> Token {
        Token::new(&address(), symbol, 18, 10, &[Some(30_000)], Chain::Ethereum, 100)
    }

    async fn stored_at(conn: &mut AsyncPgConnection, address: &Bytes) -> Vec<orm::Token> {
        token::table
            .filter(token::address.eq(address))
            .select(orm::Token::as_select())
            .load(conn)
            .await
            .expect("reading the tokens failed")
    }

    #[tokio::test]
    async fn test_insert_stores_token_by_address() {
        let (mut conn, gateway) = setup().await;

        gateway
            .insert_tokens(&[new_token("A")], &mut conn)
            .await
            .unwrap();

        let stored = stored_at(&mut conn, &address()).await;
        assert_eq!(stored.len(), 1);
        let row = &stored[0];
        assert_eq!(
            (&row.address, row.symbol.as_str(), row.decimals, row.tax, &row.gas, row.quality),
            (&address(), "A", 18, 10, &vec![Some(30_000)], 100)
        );
    }

    #[tokio::test]
    async fn test_insert_keeps_the_stored_token() {
        let (mut conn, gateway) = setup().await;
        gateway
            .insert_tokens(&[new_token("OLD")], &mut conn)
            .await
            .unwrap();

        gateway
            .insert_tokens(&[new_token("NEW")], &mut conn)
            .await
            .unwrap();

        let stored = stored_at(&mut conn, &address()).await;
        assert_eq!(stored.len(), 1);
        assert_eq!(stored[0].symbol, "OLD");
    }

    #[tokio::test]
    async fn test_insert_takes_one_address_twice() {
        let (mut conn, gateway) = setup().await;

        gateway
            .insert_tokens(&[new_token("A"), new_token("B")], &mut conn)
            .await
            .unwrap();

        let stored = stored_at(&mut conn, &address()).await;
        assert_eq!(stored.len(), 1);
        assert_eq!(stored[0].symbol, "A");
    }

    #[tokio::test]
    async fn test_insert_cuts_a_long_symbol_at_a_char_boundary() {
        let (mut conn, gateway) = setup().await;
        let symbol = format!("{}éb", "a".repeat(254));

        gateway
            .insert_tokens(&[new_token(&symbol)], &mut conn)
            .await
            .unwrap();

        assert_eq!(stored_at(&mut conn, &address()).await[0].symbol, "a".repeat(254));
    }

    fn other_address() -> Bytes {
        Bytes::from("0x00000000000000000000000000000000000000b2")
    }

    #[tokio::test]
    async fn test_update_sets_the_fields_of_the_stored_token() {
        let (mut conn, gateway) = setup().await;
        gateway
            .insert_tokens(&[new_token("OLD")], &mut conn)
            .await
            .unwrap();
        let updated =
            Token::new(&address(), "NEW", 6, 25, &[Some(40_000), None], Chain::Ethereum, 5);

        gateway
            .update_tokens(&[updated], &mut conn)
            .await
            .unwrap();

        let stored = stored_at(&mut conn, &address()).await;
        assert_eq!(stored.len(), 1);
        let row = &stored[0];
        assert_eq!(
            (row.symbol.as_str(), row.decimals, row.tax, &row.gas, row.quality),
            ("NEW", 6, 25, &vec![Some(40_000), None], 5)
        );
    }

    #[tokio::test]
    async fn test_update_skips_a_token_that_is_not_stored() {
        let (mut conn, gateway) = setup().await;
        gateway
            .insert_tokens(&[new_token("OLD")], &mut conn)
            .await
            .unwrap();
        let unknown = Token::new(&other_address(), "B", 18, 0, &[], Chain::Ethereum, 100);

        gateway
            .update_tokens(&[unknown, new_token("NEW")], &mut conn)
            .await
            .unwrap();

        assert!(stored_at(&mut conn, &other_address())
            .await
            .is_empty());
        assert_eq!(stored_at(&mut conn, &address()).await[0].symbol, "NEW");
    }

    #[tokio::test]
    async fn test_update_leaves_the_other_tokens() {
        let (mut conn, gateway) = setup().await;
        let other = Token::new(&other_address(), "B", 18, 0, &[], Chain::Ethereum, 100);
        gateway
            .insert_tokens(&[new_token("OLD"), other], &mut conn)
            .await
            .unwrap();

        gateway
            .update_tokens(&[new_token("NEW")], &mut conn)
            .await
            .unwrap();

        let others = stored_at(&mut conn, &other_address()).await;
        assert_eq!((others[0].symbol.as_str(), others[0].quality), ("B", 100));
    }

    #[tokio::test]
    async fn test_update_cuts_a_long_symbol_at_a_char_boundary() {
        let (mut conn, gateway) = setup().await;
        gateway
            .insert_tokens(&[new_token("OLD")], &mut conn)
            .await
            .unwrap();
        let symbol = format!("{}éb", "a".repeat(254));

        gateway
            .update_tokens(&[new_token(&symbol)], &mut conn)
            .await
            .unwrap();

        assert_eq!(stored_at(&mut conn, &address()).await[0].symbol, "a".repeat(254));
    }

    #[tokio::test]
    async fn test_update_names_the_token_whose_value_is_out_of_range() {
        let (mut conn, gateway) = setup().await;
        gateway
            .insert_tokens(&[new_token("OLD")], &mut conn)
            .await
            .unwrap();
        let too_high_tax = Token::new(&address(), "NEW", 18, u64::MAX, &[], Chain::Ethereum, 100);

        let err = gateway
            .update_tokens(&[too_high_tax], &mut conn)
            .await
            .unwrap_err();

        assert!(
            err.to_string()
                .contains(&address().to_string()),
            "{err}"
        );
    }
}
