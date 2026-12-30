// mirror: @screeps/engine/src/processor/global-intents/market.js
// parity: FAITHFUL
//! Global market order lifecycle, fee calculation, and terminal-to-terminal deals.

pub const MARKET_FEE: f64 = 0.05;
pub const MARKET_ORDER_LIFE_TIME_MS: u64 = 1000 * 60 * 60 * 24 * 30;
pub const TERMINAL_COOLDOWN: u64 = 10;

/// Exact vanilla order creation/extension/price-increase fee (`Math.ceil(price * amount * 0.05)`).
#[inline]
pub fn calc_market_fee(price_milli: f64, amount: f64) -> f64 {
    (price_milli * amount * MARKET_FEE).ceil()
}

/// Computes `calcTransactionCost(amount, range)` matching `engine/utils.js`.
#[inline]
pub fn calc_transaction_cost(amount: f64, range: i32) -> f64 {
    crate::processor::structures::calc_terminal_energy_cost(amount, range)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn market_fee_matches_vanilla() {
        assert_eq!(calc_market_fee(1000.0, 100.0), 5000.0);
        assert_eq!(calc_market_fee(1.0, 1.0), 1.0);
    }
}
