// Copyright (C) Parity Technologies (UK) Ltd.
// SPDX-License-Identifier: Apache-2.0

// Licensed under the Apache License, Version 2.0 (the "License");
// you may not use this file except in compliance with the License.
// You may obtain a copy of the License at
//
// 	http://www.apache.org/licenses/LICENSE-2.0
//
// Unless required by applicable law or agreed to in writing, software
// distributed under the License is distributed on an "AS IS" BASIS,
// WITHOUT WARRANTIES OR CONDITIONS OF ANY KIND, either express or implied.
// See the License for the specific language governing permissions and
// limitations under the License.

//! The runtime migrations per release.

use crate::Runtime;

/// Unreleased migrations. Add new ones here:
pub type Unreleased = (
	// stable2609-2: adds the registration base deposit to each stored signed-phase
	// `SubmissionMetadata`. `VersionedMigration` (storage version 0 -> 1).
	pallet_election_provider_multi_block::signed::migrations::v1::MigrateV0ToV1<Runtime>,
	// individuality v0.3.1 gave `AccountNameRecord` a `chat` field on each of `lite`/`full`.
	// Live `AccountNames` entries are in the old two-`Option<BaseLabel>` shape and would fail
	// to decode. `VersionedMigration`, so it is self-guarding and cannot run twice.
	indiv_pallet_dotns_gateway::migration::MigrateV0ToV1<Runtime>,
	// Storage-version bootstrap for the two pallets added in this release, as upstream
	// `next-asset-hub-paseo` carries them. Both are `VersionedMigration`s over empty maps here.
	indiv_pallet_scarcity::migration::MigrateV0ToV1<Runtime>,
	indiv_pallet_scarcity::migration::MigrateV1ToV2<Runtime>,
	indiv_pallet_nft_claims::migration::MigrateV0ToV1<Runtime>,
	// stable2611 (polkadot-sdk#12876): `LastProcessedHrmpMessage` gains the HRMP sender.
	// `VersionedMigration` (storage version 3 -> 4).
	cumulus_pallet_parachain_system::migration::MigrateV3ToV4<Runtime>,
	// polkadot-sdk#13333: `ChildBountyCount` left the pallet; its raw value is still on chain.
	RemoveChildBountyCount,
);

frame_support::parameter_types! {
	pub const ChildBountiesPalletName: &'static str = "ChildBounties";
	pub const ChildBountyCountStorageName: &'static str = "ChildBountyCount";
}

/// Removes the raw `ChildBounties::ChildBountyCount` value, which the pallet no longer declares.
pub type RemoveChildBountyCount = frame_support::migrations::RemoveStorage<
	ChildBountiesPalletName,
	ChildBountyCountStorageName,
	<Runtime as frame_system::Config>::DbWeight,
>;

/// Migrations/checks that do not need to be versioned and can run on every update.
pub type Permanent = pallet_xcm::migration::MigrateToLatestXcmVersion<crate::Runtime>;

/// All single block migrations that will run on the next runtime upgrade.
pub type SingleBlockMigrations = (Unreleased, Permanent);

/// MBM migrations to apply on runtime upgrade.
#[cfg(not(feature = "runtime-benchmarks"))]
pub type MbmMigrations = (
	// Scarcity `Instances` v2 -> v3: each value becomes a `Location`. It starts once the
	// single-block `MigrateV1ToV2` above has left the pallet at version 2, and is a no-op on
	// any other version.
	indiv_pallet_scarcity::migration::v3::MigrateToLocations<Runtime>,
);
