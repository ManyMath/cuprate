// SPDX-License-Identifier: GPL-3.0-only
//
// Ported from Monero P2Pool <https://github.com/SChernykh/p2pool>:
// `BlockTemplate::update` and `get_block_reward` in `src/block_template.cpp`,
// and `TxMempoolData::operator<` in `src/common.h`, at commit
// 9fee040ce0f8cc85729c53441994f33df429f144.
//
// Copyright (c) 2021-2026 SChernykh <https://github.com/SChernykh>
// Copyright (c) 2026 Cuprate Contributors
//
// This program is free software: you can redistribute it and/or modify
// it under the terms of the GNU General Public License as published by
// the Free Software Foundation, version 3.
//
// This program is distributed in the hope that it will be useful, but
// WITHOUT ANY WARRANTY; without even the implied warranty of
// MERCHANTABILITY or FITNESS FOR A PARTICULAR PURPOSE. See the GNU
// General Public License for more details.
//
// You should have received a copy of the GNU General Public License
// along with this program. If not, see <https://www.gnu.org/licenses/>.

//! p2pool's transaction selection.
//!
//! Left out from p2pool: the 5 second minimum age, the p2p packet size
//! limit, and shuffling the selected transactions.

use std::cmp::Ordering;

use cuprate_consensus_rules::{blocks::ContextToVerifyBlock, miner_tx::calculate_block_reward};
use cuprate_helper::cast::usize_to_u64;
use cuprate_txpool::{types::TransactionHash, TxEntry};

/// How far back a transaction may replace one already selected.
const MAX_REPLACEMENT_DEPTH: usize = 100;

/// Selects the transactions from `tx_entries` that pay the most for a block,
/// with at most `max_total_weight` of them.
///
/// `miner_tx_weight` is the miner transaction's weight, or an estimate of it.
///
/// <https://github.com/SChernykh/p2pool/blob/9fee040ce0f8cc85729c53441994f33df429f144/src/block_template.cpp#L381-L463>
pub(super) fn select_transactions(
    context: &ContextToVerifyBlock,
    mut tx_entries: Vec<TxEntry>,
    miner_tx_weight: usize,
    max_total_weight: usize,
) -> Vec<TransactionHash> {
    let median_weight = context.median_weight_for_block_reward;
    let reward = |fees: u64, weight: usize| block_reward(context, fees, weight);

    tx_entries.sort_unstable_by(compare);

    // Below the median there is no penalty, so take every transaction.
    let total_weight = tx_entries.iter().map(|tx| tx.weight).sum::<usize>();
    if total_weight + miner_tx_weight <= median_weight && total_weight <= max_total_weight {
        return tx_entries.into_iter().map(|tx| tx.id).collect();
    }

    // p2pool finds that this is usually no more than 0.5 micronero
    // away from the optimal knapsack solution.
    let mut final_reward = reward(0, miner_tx_weight);
    let mut final_fees = 0_u64;
    let mut final_weight = miner_tx_weight;
    let mut selected: Vec<&TxEntry> = Vec::new();

    for tx in &tx_entries {
        let mut choice = None;

        let weight = final_weight + tx.weight;
        if weight - miner_tx_weight <= max_total_weight {
            let new_reward = reward(final_fees.saturating_add(tx.fee), weight);
            if new_reward > final_reward {
                final_reward = new_reward;
                choice = Some(selected.len());
            }
        }

        // Above the median, try replacing one of the last transactions, which pay less per byte.
        if weight > median_weight {
            let n = selected.len();
            for j in (n.saturating_sub(MAX_REPLACEMENT_DEPTH)..n).rev() {
                let prev_tx = selected[j];
                let weight = weight - prev_tx.weight;
                if weight - miner_tx_weight > max_total_weight {
                    continue;
                }

                let new_reward = reward((final_fees - prev_tx.fee).saturating_add(tx.fee), weight);
                if new_reward > final_reward {
                    final_reward = new_reward;
                    choice = Some(j);
                }
            }
        }

        match choice {
            Some(j) if j == selected.len() => {
                selected.push(tx);
                final_fees = final_fees.saturating_add(tx.fee);
                final_weight += tx.weight;
            }
            Some(j) => {
                let prev_tx = std::mem::replace(&mut selected[j], tx);
                final_fees = (final_fees - prev_tx.fee).saturating_add(tx.fee);
                final_weight = final_weight + tx.weight - prev_tx.weight;
            }
            None => {}
        }
    }

    selected.into_iter().map(|tx| tx.id).collect()
}

/// The reward for a block of `weight` that collects `fees`, zero past twice the median weight.
///
/// <https://github.com/SChernykh/p2pool/blob/9fee040ce0f8cc85729c53441994f33df429f144/src/block_template.cpp#L173-L194>
fn block_reward(context: &ContextToVerifyBlock, fees: u64, weight: usize) -> u64 {
    let median_weight = context.median_weight_for_block_reward;
    if weight > 2 * median_weight {
        return 0;
    }

    calculate_block_reward(
        weight,
        median_weight,
        context.already_generated_coins,
        context.current_hf,
    )
    .saturating_add(fees)
}

/// Higher fee per byte first, then smaller transactions, which add less penalty.
///
/// Unlike p2pool, older transactions come before the hash breaks a tie, as in monerod.
///
/// <https://github.com/SChernykh/p2pool/blob/9fee040ce0f8cc85729c53441994f33df429f144/src/common.h#L479-L506>
fn compare(a: &TxEntry, b: &TxEntry) -> Ordering {
    // `fee / weight` compared by cross-multiplication.
    let a_rate = u128::from(a.fee) * u128::from(usize_to_u64(b.weight));
    let b_rate = u128::from(b.fee) * u128::from(usize_to_u64(a.weight));
    b_rate
        .cmp(&a_rate)
        .then_with(|| a.weight.cmp(&b.weight))
        .then_with(|| a.received_at.cmp(&b.received_at))
        .then_with(|| a.id.cmp(&b.id))
}
