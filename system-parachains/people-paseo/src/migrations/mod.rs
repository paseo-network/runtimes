// Copyright (C) Parity Technologies (UK) Ltd.
// This file is part of Individuality.
// SPDX-License-Identifier: Apache-2.0

// Licensed under the Apache License, Version 2.0 (the "License");
// you may not use this file except in compliance with the License.
// You may obtain a copy of the License at
//
// http://www.apache.org/licenses/LICENSE-2.0
//
// Unless required by applicable law or agreed to in writing, software
// distributed under the License is distributed on an "AS IS" BASIS,
// WITHOUT WARRANTIES OR CONDITIONS OF ANY KIND, either express or implied.
// See the License for the specific language governing permissions and
// limitations under the License.

use super::*;

pub mod coinage;
pub mod ring_roots;
use alloc::vec::Vec;
use assets_common::{
	local_and_foreign_assets::ForeignAssetReserveData,
	migrations::foreign_assets_reserves::ForeignAssetsReservesProvider,
};
use xcm::v5::{Junction::Parachain, Location};

/// Unreleased migrations. Add new ones here:
pub type Unreleased = (
	//
	// 🔴 MUST RUN BEFORE ANYTHING THAT READS A RING ROOT.
	//
	// PASEO-LOCAL. v0.3.1's `verifiable` bump shrinks `Members::Root.root` from 768 to 288 bytes
	// (it stores only the ring commitment; the 480-byte KZG verifier key is now re-derived). The
	// 24 live records are in the old layout and `RingRoot`'s hand-written `Decode` reads them
	// **without error** — every ring would present the same root. Strips the inlined key.
	ring_roots::MigrateRingRootsToCommitmentOnly,
	//
	// PASEO-LOCAL. Unit A of the coinage migration: adopt the pre-existing coin population into
	// instance 0, seeded from the removed `UnderlyingAssetId`.
	//
	// Ordering, all load-bearing:
	//   1. AFTER `SeedNetworkSuffix`. Coinage aliases derive from product contexts, which splice
	//      the network suffix; the suffix must be in state before anything reads it back out.
	//   2. BEFORE units B and C, which run as MBMs. Both phrase their invariants against
	//      `Instances[0]`, and every coinage call reads it.
	//
	// The instance is seeded `Sufficient` and native-unit-preserving, so no paid-unload fee path
	// changes denomination. (The earlier note here referenced `CoinageFeeConversion`, the
	// fail-closed adapter that has since been replaced by the on-chain AMM.)
	coinage::SeedCoinageInstanceZero,
	// Storage-version bootstrap for the pallet added in this release, as upstream
	// `next-people-paseo` carries it. Single use: remove once the upgrade carrying it is live.
	indiv_pallet_nft_credits::migration::MigrateV0ToV1<Runtime>,
	// Single use! - remove once the upgrade carrying it is live. Adds `newly_recognized: false`
	// to every `Recognized` participant and bumps `Score` to storage version 2. Must run after
	// `MigrateV0ToV1` (version 1).
	indiv_pallet_score::migration::MigrateV1ToV2<Runtime>,
	// Single use! - remove once the upgrade carrying it is live.
	indiv_pallet_airdrop::migration::MigrateV0ToV1<Runtime>,
	// Single use! - remove once the upgrade carrying it is live.
	indiv_pallet_game::migration::MigrateV0ToV1<Runtime>,
	// Single use! - remove once the upgrade carrying it is live.
	indiv_pallet_game::migration::MigrateV1ToV2<Runtime, people::PlayerStatementLimitBeforeV2>,
	// Single use! - remove once the upgrade carrying it is live.
	// stable2611 (polkadot-sdk#12876): `LastProcessedHrmpMessage` gains the HRMP sender.
	cumulus_pallet_parachain_system::migration::MigrateV3ToV4<Runtime>,
);

/// Migrations/checks that do not need to be versioned and can run on every update.
pub type Permanent = pallet_xcm::migration::MigrateToLatestXcmVersion<Runtime>;

/// All migrations that will run on the next runtime upgrade.
pub type SingleBlockMigrations = (Unreleased, Permanent);

/// MBM migrations to apply on runtime upgrade.
///
/// `pallet_assets::Config::ReserveData` changed from `()` to `ForeignAssetReserveData`, so the
/// per-asset reserve entries must be backfilled from the previously hardcoded XCM rules.
pub type MbmMigrations = (
	assets_common::migrations::foreign_assets_reserves::ForeignAssetsReservesMigration<
		Runtime,
		(),
		PeoplePaseoAssetsReservesProvider,
	>,
	// Units B and C of the coinage migration. B rebuilds the anti-replay set and moves every
	// per-owner and per-recycler key; C relocates the 15 recycler collections inside
	// `pallet-members`. C takes its denominations from the double map unit A seeded rather than
	// from the legacy markers B drops, so B and C are order-independent between themselves — but
	// both require A, which runs single-block in `Unreleased` above.
	coinage::MigrateCoinageToInstances,
	coinage::RelocateCoinageRecyclerCollections,
	// Single use! - remove once the upgrade carrying it is live. Backfills
	// `PeopleLite::CounterForLitePeople` now that `LitePeople` is a counted map.
	indiv_pallet_people_lite::migration::v1::LazyMigrationV0ToV1<Runtime>,
	// Single use! - remove once the upgrade carrying it is live. Adds a `RecognitionHistory` to
	// every `People::People` record and bumps `People` to storage version 1.
	indiv_pallet_people::migration::MigrateV0ToV1<Runtime>,
	// Single use! - remove once the upgrade carrying it is live. Records the granted allowance in
	// every `Resources` statement store entry and notification registration, and bumps
	// `Resources` to storage version 1.
	indiv_pallet_resources::migration::v1::RecordGrantedAllowances<Runtime>,
	// Single use! - remove once the upgrade carrying it is live. Turns every `Honour::Points`
	// record into `PointInfo::Active` and bumps `Honour` to storage version 1.
	indiv_pallet_honour::migration::v1::MigratePointsToActive<Runtime>,
	// Single use! - remove once the upgrade carrying it is live. Removes the `Resources` username
	// storage, rewrites every `Resources::Consumers` entry without its usernames and with the
	// current statement limit as its granted allowance, and bumps `Resources` to storage version
	// 2. Must run after `RecordGrantedAllowances` (version 1).
	indiv_pallet_resources::migration::v2::RecordConsumerAllowances<Runtime>,
	// Single use! - remove once the upgrade carrying it is live, with `people::V2PlayDeposit`,
	// `people::PlayDepositReason` and the items in the code debt of `indiv_pallet_game`.
	// Check first that no account holds `people::PlayDepositReason`. Releases the play deposits,
	// removes the invites and bumps `Game` to storage version 3. Needs `Game` at version 2, which
	// the single-block `MigrateV1ToV2` in `Unreleased` sets before any multi-block step runs.
	indiv_pallet_game::migration::v3::MigrateV2ToV3<Runtime, people::V2PlayDeposit, Balance>,
);

fn reserve_data_for(asset_id: &Location) -> Option<ForeignAssetReserveData> {
	let (parents, interior) = asset_id.unpack();
	if parents != 1 {
		return None;
	}
	let reserve = match interior.first() {
		Some(Parachain(id)) => Location::new(1, [Parachain(*id)]),
		_ => return None,
	};
	Some((reserve, false).into())
}

pub struct PeoplePaseoAssetsReservesProvider;
impl ForeignAssetsReservesProvider for PeoplePaseoAssetsReservesProvider {
	type ReserveData = ForeignAssetReserveData;

	fn reserves_for(asset_id: &Location) -> Vec<Self::ReserveData> {
		reserve_data_for(asset_id).into_iter().collect()
	}

	#[cfg(feature = "try-runtime")]
	fn check_reserves_for(asset_id: &Location, reserves: Vec<Self::ReserveData>) -> bool {
		reserves == Self::reserves_for(asset_id)
	}
}
