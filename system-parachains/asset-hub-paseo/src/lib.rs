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

//! # Asset Hub Paseo Runtime
//!
//! Asset Hub Paseo is a parachain that provides an interface to create, manage, and use assets.
//! Assets may be fungible or non-fungible.
//!
//! ## Renaming
//!
//! This chain was originally known as "Statemint". You may see references to Statemint, Statemine,
//! and Westmint throughout the codebase. These are synonymous with "Asset Hub Polkadot, Kusama, and
//! Westend", respectively.
//!
//! ## Assets
//!
//! - Fungibles: Configuration of `pallet-assets`.
//! - Non-Fungibles (NFTs): Configuration of `pallet-uniques`.
//!
//! ## Other Functionality
//!
//! ### Native Balances
//!
//! Asset Hub Paseo uses its parent PAS token as its native asset.
//!
//! ### Governance
//!
//! As a system parachain, Asset Hub defers its governance (namely, its `Root` origin), to its
//! Relay Chain parent, Paseo.
//!
//! ### Collator Selection
//!
//! Asset Hub uses `pallet-collator-selection`, a simple first-come-first-served registration
//! system where collators can reserve a small bond to join the block producer set. There is no
//! slashing.
//!
//! ### XCM
//!
//! Because Asset Hub is fully under the control of the Relay Chain, it is meant to be a
//! `TrustedTeleporter`. It can also serve as a reserve location to other parachains for DOT as well
//! as other local assets.

#![cfg_attr(not(feature = "std"), no_std)]
#![recursion_limit = "512"]

// Make the WASM binary available.
#[cfg(feature = "std")]
include!(concat!(env!("OUT_DIR"), "/wasm_binary.rs"));

#[cfg(all(not(feature = "paseo-ahm"), feature = "on-chain-release-build"))]
compile_error!("Asset Hub migration requires the `paseo-ahm` feature");

extern crate alloc;

// AHM v2 migration wiring. Kept out of the on-chain build.
#[cfg(all(feature = "ahm-v2", not(feature = "on-chain-release-build")))]
mod ahm_v2;
// Genesis preset configurations.
pub mod bridge_to_ethereum_config;
pub mod genesis_config_presets;
pub mod governance;
pub mod migrations;
mod psm;
#[cfg(all(test, feature = "try-runtime"))]
mod remote_tests;
pub mod staking;
pub mod treasury;
mod weights;
pub mod xcm_config;

use crate::governance::WhitelistedCaller;
use alloc::{borrow::Cow, vec, vec::Vec};
use assets_common::{
	foreign_creators::ForeignCreators,
	local_and_foreign_assets::{ForeignAssetReserveData, LocalFromLeft, TargetFromLeft},
	matching::{FromNetwork, FromSiblingParachain},
	AssetIdForTrustBackedAssetsConvert,
};
use core::cmp::Ordering;
use cumulus_pallet_parachain_system::{AnyRelayNumber, RelaychainDataProvider};
use cumulus_primitives_core::{AggregateMessageOrigin, ParaId};
use frame_support::traits::EnsureOrigin;
use governance::{pallet_custom_origins, GeneralAdmin, StakingAdmin, Treasurer, TreasurySpender};
use paseo_runtime_constants::time::{DAYS as RC_DAYS, HOURS as RC_HOURS, MINUTES as RC_MINUTES};
use polkadot_core_primitives::AccountIndex;
use sp_api::impl_runtime_apis;
use sp_core::{crypto::KeyTypeId, ConstU128, Get, OpaqueMetadata};
use sp_runtime::{
	generic, impl_opaque_keys,
	traits::{
		AccountIdConversion, AccountIdLookup, BlakeTwo256, Block as BlockT, ConvertInto,
		IdentityLookup, Verify,
	},
	transaction_validity::{TransactionSource, TransactionValidity},
	ApplyExtrinsicResult, FixedU128, MultiSignature, MultiSigner, Perbill, Permill,
};
use xcm::latest::prelude::*;
use xcm_runtime_apis::{
	dry_run::{CallDryRunEffects, Error as XcmDryRunApiError, XcmDryRunEffects},
	fees::Error as XcmPaymentApiError,
};

use sp_version::RuntimeVersion;

use codec::{Decode, DecodeWithMemTracking, Encode, MaxEncodedLen};
use frame_support::{
	construct_runtime,
	dispatch::DispatchClass,
	dynamic_params::{dynamic_pallet_params, dynamic_params},
	genesis_builder_helper::{build_state, get_preset},
	migrations::ForceUnstuckOnFailedMigration,
	ord_parameter_types, parameter_types,
	traits::{
		fungible::{self, HoldConsideration},
		fungibles,
		tokens::imbalance::{ResolveAssetTo, ResolveTo},
		AsEnsureOriginWithArg, ConstBool, ConstU16, ConstU32, ConstU64, ConstU8,
		ConstantStoragePrice, Contains, ContainsPair, EitherOf, EitherOfDiverse, Equals,
		InstanceFilter, LinearStoragePrice, NeverEnsureOrigin, PrivilegeCmp, TransformOrigin,
		WithdrawReasons,
	},
	weights::{ConstantMultiplier, Weight},
	PalletId,
};
use frame_system::{
	limits::{BlockLength, BlockWeights},
	pallet_prelude::BlockNumberFor,
	EnsureRoot, EnsureRootWithSuccess, EnsureSigned, EnsureSignedBy,
};
use indiv_precompile_nft_claims::NftClaimsMinter;
use indiv_precompile_personhood::PersonhoodCheck;
use indiv_precompile_scarcity::{ScarcityCollection, ScarcityFactory};
use pallet_asset_conversion_precompiles::AssetConversion as AssetConversionPrecompile;
use pallet_assets_precompiles::{
	Erc20TransferLogsCallback, ForeignIdConfig, InlineIdConfig, ERC20,
};
use pallet_nfts::PalletFeatures;
use pallet_nomination_pools::PoolId;
use pallet_vesting_precompiles::Vesting as VestingPrecompile;
use pallet_xcm_precompiles::XcmPrecompile;
use parachains_common::{
	message_queue::*, AccountId, AssetIdForTrustBackedAssets, AuraId, Balance, BlockNumber, Hash,
	Header, Nonce, Signature,
};
use paseo_runtime_constants::system_parachain::PEOPLE_ID;
use sp_runtime::Debug;
use system_parachains_constants::{
	async_backing::{
		AVERAGE_ON_INITIALIZE_RATIO, HOURS, MAXIMUM_BLOCK_WEIGHT, MINUTES, NORMAL_DISPATCH_RATIO,
	},
	paseo::{
		consensus::{
			elastic_scaling::{BLOCK_PROCESSING_VELOCITY, UNINCLUDED_SEGMENT_CAPACITY},
			RELAY_CHAIN_SLOT_DURATION_MILLIS,
		},
		currency::*,
		fee::WeightToFee as PaseoWeightToFee,
	},
};
use xcm::{
	latest::prelude::{AssetId, BodyId},
	Version as XcmVersion, VersionedAsset, VersionedAssetId, VersionedAssets, VersionedLocation,
	VersionedXcm,
};
use xcm_config::{
	DotLocation, ForeignAssetsConvertedConcreteId, LocationToAccountId,
	PoolAssetsConvertedConcreteId, RelayChainLocation, TrustBackedAssetsConvertedConcreteId,
	TrustBackedAssetsPalletLocation, XcmOriginToTransactDispatchOrigin,
};

#[cfg(any(feature = "std", test))]
pub use sp_runtime::BuildStorage;

// Paseo imports
use pallet_xcm::{EnsureXcm, IsVoiceOfBody};
use polkadot_runtime_common::{
	claims as pallet_claims, prod_or_fast, BlockHashCount, SlowAdjustingFeeUpdate,
};
use weights::{BlockExecutionWeight, ExtrinsicBaseWeight, RocksDbWeight};

impl_opaque_keys! {
	#[derive(MaxEncodedLen)]
	pub struct SessionKeys {
		pub aura: Aura,
	}
}

#[sp_version::runtime_version]
pub const VERSION: RuntimeVersion = RuntimeVersion {
	impl_name: Cow::Borrowed("asset-hub-paseo"),
	spec_name: Cow::Borrowed("asset-hub-paseo"),
	authoring_version: 1,
	spec_version: 2_007_000,
	impl_version: 0,
	apis: RUNTIME_API_VERSIONS,
	// BUMPED 16 -> 17 for the individuality v0.3.1 port. This is mandatory, not hygiene:
	// `indiv_pallet_alias_accounts::AsRingAlias` was removed from `TxExtension`, which changes
	// the transaction extension tuple that every signer must construct. `AsRingAlias` is
	// present in live Asset Hub metadata today, so an unbumped `transaction_version` would let
	// wallets keep building the old, now-undecodable, extension payload.
	//
	// BUMPED 17 -> 18: the W3S `AuthorizeValueTransfer` extension was replaced by the unit `()`
	// extension in slot 0 of the `TxExtension` origin-modifier tuple (as upstream), which changes
	// the transaction extension tuple that every signer must construct. Mandatory, not hygiene: an
	// unbumped `transaction_version` would let wallets keep building the old, now-undecodable,
	// extension payload.
	//
	// BUMPED 18 -> 19: `indiv_pallet_scarcity::extension::AsScarcity` joined the origin-modifier
	// tuple of `TxExtension` (as upstream `next-asset-hub-paseo`), which changes the transaction
	// extension tuple that every signer must construct.
	//
	// BUMPED 19 -> 22 (individuality-community#101, aligned with upstream `next-asset-hub-paseo`):
	// the transaction extensions are now versioned. V0 is the frozen fellowship Asset Hub
	// pipeline that signed (V4) and Ethereum transactions use; the Individuality extensions,
	// now led by `pallet_verify_signature::VerifySignature`, moved to the V1 general pipeline.
	// Every signer must refresh metadata and rebuild its transactions.
	transaction_version: 22,
	system_version: 1,
};

/// The Aura slot duration in milliseconds. One collator authors every block in a 24s slot.
pub const SLOT_DURATION: u64 = 24_000;

parameter_types! {
	pub const Version: RuntimeVersion = VERSION;
	pub RuntimeBlockLength: BlockLength =
		BlockLength::builder()
			.max_length(5 * 1024 * 1024)
			.modify_max_length_for_class(DispatchClass::Normal, |m| {
				*m = NORMAL_DISPATCH_RATIO * *m
			})
			.build();
	pub RuntimeBlockWeights: BlockWeights = BlockWeights::builder()
		.base_block(BlockExecutionWeight::get())
		.for_class(DispatchClass::all(), |weights| {
			weights.base_extrinsic = ExtrinsicBaseWeight::get();
		})
		.for_class(DispatchClass::Normal, |weights| {
			weights.max_total = Some(NORMAL_DISPATCH_RATIO * MAXIMUM_BLOCK_WEIGHT);
		})
		.for_class(DispatchClass::Operational, |weights| {
			weights.max_total = Some(MAXIMUM_BLOCK_WEIGHT);
			// Operational transactions have some extra reserved space, so that they
			// are included even if block reached `MAXIMUM_BLOCK_WEIGHT`.
			weights.reserved = Some(
				MAXIMUM_BLOCK_WEIGHT - NORMAL_DISPATCH_RATIO * MAXIMUM_BLOCK_WEIGHT
			);
		})
		.avg_block_initialization(AVERAGE_ON_INITIALIZE_RATIO)
		.build_or_panic();
	pub const SS58Prefix: u8 = paseo_runtime_constants::SS58_PREFIX;
}

/// Calls that are temporarily disabled at the runtime level.
///
/// The network is transitioning to a higher validator self-stake requirement
/// (`MinValidatorBond`). During this transition, `reap_stash` is filtered out to protect
/// previously-safe validators from getting permissionlessly reaped during the transition period.
///
/// The filter is intended to be removed once the transition completes and all active set validators
/// are consistently above the new minimum. Other staking calls remain permitted.
pub struct AllExceptReapStash;
impl Contains<RuntimeCall> for AllExceptReapStash {
	fn contains(call: &RuntimeCall) -> bool {
		!matches!(call, RuntimeCall::Staking(pallet_staking_async::Call::reap_stash { .. }))
	}
}

// Configure FRAME pallets to include in runtime.
impl frame_system::Config for Runtime {
	#[cfg(all(feature = "ahm-v2", not(feature = "on-chain-release-build")))]
	type BaseCallFilter = frame_support::traits::InsideBoth<AllExceptReapStash, CtMigrator>;
	#[cfg(not(all(feature = "ahm-v2", not(feature = "on-chain-release-build"))))]
	type BaseCallFilter = AllExceptReapStash;
	type BlockWeights = RuntimeBlockWeights;
	type BlockLength = RuntimeBlockLength;
	type AccountId = AccountId;
	type RuntimeCall = RuntimeCall;
	type Lookup = AccountIdLookup<AccountId, ()>;
	type Nonce = Nonce;
	type Hash = Hash;
	type Hashing = BlakeTwo256;
	type Block = Block;
	type RuntimeEvent = RuntimeEvent;
	type RuntimeTask = RuntimeTask;
	type RuntimeOrigin = RuntimeOrigin;
	type BlockHashCount = BlockHashCount;
	type DbWeight = RocksDbWeight;
	type Version = Version;
	type PalletInfo = PalletInfo;
	type OnNewAccount = pallet_revive::AutoMapper<Runtime>;
	type OnKilledAccount = pallet_revive::AutoMapper<Runtime>;
	type AccountData = pallet_balances::AccountData<Balance>;
	type SystemWeightInfo = weights::frame_system::WeightInfo<Runtime>;
	type ExtensionsWeightInfo = weights::frame_system_extensions::WeightInfo<Runtime>;
	type SS58Prefix = SS58Prefix;
	type OnSetCode = cumulus_pallet_parachain_system::ParachainSetCode<Self>;
	type MaxConsumers = ConstU32<64>;
	type SingleBlockMigrations = migrations::SingleBlockMigrations;
	type MultiBlockMigrator = MultiBlockMigrations;
	type PreInherents = ();
	type PostInherents = ();
	type PostTransactions = ();
}

parameter_types! {
	pub MbmServiceWeight: Weight = Perbill::from_percent(80) * RuntimeBlockWeights::get().max_block;
}

impl pallet_migrations::Config for Runtime {
	type RuntimeEvent = RuntimeEvent;
	#[cfg(not(feature = "runtime-benchmarks"))]
	type Migrations = migrations::MbmMigrations;
	// Benchmarks need mocked migrations to guarantee that they succeed.
	#[cfg(feature = "runtime-benchmarks")]
	type Migrations = pallet_migrations::mock_helpers::MockedMigrations;
	type CursorMaxLen = ConstU32<65_536>;
	type IdentifierMaxLen = ConstU32<256>;
	type MigrationStatusHandler = ();
	type FailedMigrationHandler = ForceUnstuckOnFailedMigration;
	type MaxServiceWeight = MbmServiceWeight;
	type WeightInfo = weights::pallet_migrations::WeightInfo<Runtime>;
}

impl pallet_timestamp::Config for Runtime {
	/// A timestamp: milliseconds since the unix epoch.
	type Moment = u64;
	type OnTimestampSet = Aura;
	type MinimumPeriod = ConstU64<0>;
	type WeightInfo = weights::pallet_timestamp::WeightInfo<Runtime>;
}

impl pallet_authorship::Config for Runtime {
	type FindAuthor = pallet_session::FindAccountFromAuthorIndex<Self, Aura>;
	type EventHandler = (CollatorSelection,);
}

parameter_types! {
	// This comes from system_parachains_constants::polkadot::currency and is the ED for all system
	// parachains. For Asset Hub in particular, we set it to 1/10th of the amount.
	pub const ExistentialDeposit: Balance = SYSTEM_PARA_EXISTENTIAL_DEPOSIT / 10;
}

impl pallet_balances::Config for Runtime {
	type MaxLocks = ConstU32<50>;
	/// The type for recording an account's balance.
	type Balance = Balance;
	/// The ubiquitous event type.
	type RuntimeEvent = RuntimeEvent;
	type DustRemoval = Dap;
	type ExistentialDeposit = ExistentialDeposit;
	type AccountStore = System;
	type WeightInfo = weights::pallet_balances::WeightInfo<Runtime>;
	type MaxReserves = ConstU32<50>;
	type ReserveIdentifier = [u8; 8];
	type RuntimeHoldReason = RuntimeHoldReason;
	type RuntimeFreezeReason = RuntimeFreezeReason;
	type DoneSlashHandler = ();
}

parameter_types! {
	pub UnvestedFundsAllowedWithdrawReasons: WithdrawReasons =
		WithdrawReasons::except(WithdrawReasons::TRANSFER | WithdrawReasons::RESERVE);
}

impl pallet_vesting::Config for Runtime {
	type RuntimeEvent = RuntimeEvent;
	type Currency = Balances;
	type BlockNumberToBalance = ConvertInto;
	type MinVestedTransfer = ExistentialDeposit;
	type WeightInfo = weights::pallet_vesting::WeightInfo<Runtime>;
	type UnvestedFundsAllowedWithdrawReasons = UnvestedFundsAllowedWithdrawReasons;
	/// Note for wallets and implementers: This means that vesting schedules are evaluated with the
	/// block number of the Relay Chain, not the parachain. This is because with Coretime and Async
	/// Backing, parachain block numbers may not be a good proxy for time. Vesting schedules should
	/// be set accordingly.
	type BlockNumberProvider = RelaychainDataProvider<Runtime>;
	const MAX_VESTING_SCHEDULES: u32 = 28;
}

parameter_types! {
	/// Relay Chain `TransactionByteFee` / 10
	pub const TransactionByteFee: Balance = system_parachains_constants::paseo::fee::TRANSACTION_BYTE_FEE;
}

impl pallet_transaction_payment::Config for Runtime {
	type RuntimeEvent = RuntimeEvent;
	type OnChargeTransaction = pallet_transaction_payment::FungibleAdapter<
		Balances,
		ResolveTo<staking::DapStagingAccount, Balances>,
	>;
	type WeightToFee = PaseoWeightToFee<Self>;
	type LengthToFee = ConstantMultiplier<Balance, TransactionByteFee>;
	type FeeMultiplierUpdate = SlowAdjustingFeeUpdate<Self>;
	type OperationalFeeMultiplier = ConstU8<5>;
	type WeightInfo = weights::pallet_transaction_payment::WeightInfo<Self>;
}

#[cfg(feature = "runtime-benchmarks")]
impl pallet_transaction_payment::BenchmarkConfig for Runtime {}

parameter_types! {
	pub const AssetDeposit: Balance = system_para_deposit(1, 190);
	pub const AssetAccountDeposit: Balance = system_para_deposit(1, 16);
	pub const AssetsStringLimit: u32 = 50;
	/// Key = 32 bytes, Value = 36 bytes (32+1+1+1+1)
	// https://github.com/paritytech/substrate/blob/069917b/frame/assets/src/lib.rs#L257L271
	pub const MetadataDepositBase: Balance = system_para_deposit(1, 68);
	pub const MetadataDepositPerByte: Balance = system_para_deposit(0, 1);
}

/// We allow root to execute privileged asset operations.
pub type AssetsForceOrigin = EnsureRoot<AccountId>;

/// Precompile address identifiers (embedded at bytes [16..18] of the H160 address).
const TRUST_BACKED_ASSETS_PRECOMPILE: u16 = 0x0120;
const FOREIGN_ASSETS_PRECOMPILE: u16 = 0x0220;
const POOL_ASSETS_PRECOMPILE: u16 = 0x0320;

// Called "Trust Backed" assets because these are generally registered by some account, and users of
// the asset assume it has some claimed backing. The pallet is called `Assets` in
// `construct_runtime` to avoid breaking changes on storage reads.
pub type TrustBackedAssetsInstance = pallet_assets::Instance1;
type TrustBackedAssetsCall = pallet_assets::Call<Runtime, TrustBackedAssetsInstance>;
impl pallet_assets::Config<TrustBackedAssetsInstance> for Runtime {
	type RuntimeEvent = RuntimeEvent;
	type Balance = Balance;
	type AssetId = AssetIdForTrustBackedAssets;
	type AssetIdParameter = codec::Compact<AssetIdForTrustBackedAssets>;
	type Currency = Balances;
	type CreateOrigin = AsEnsureOriginWithArg<EnsureSigned<AccountId>>;
	type ForceOrigin = AssetsForceOrigin;
	type AssetDeposit = AssetDeposit;
	type MetadataDepositBase = MetadataDepositBase;
	type MetadataDepositPerByte = MetadataDepositPerByte;
	type ApprovalDeposit = ExistentialDeposit;
	type StringLimit = AssetsStringLimit;
	type Freezer = AssetsFreezer;
	type Holder = AssetsHolder;
	type Extra = ();
	type WeightInfo = weights::pallet_assets_local::WeightInfo<Runtime>;
	type CallbackHandle = Erc20TransferLogsCallback<
		Runtime,
		InlineIdConfig<{ TRUST_BACKED_ASSETS_PRECOMPILE }>,
		TrustBackedAssetsInstance,
	>;
	type AssetIdAllocator = pallet_assets::AutoIncAssetId<Runtime, TrustBackedAssetsInstance>;
	type AssetAccountDeposit = AssetAccountDeposit;
	type RemoveItemsLimit = frame_support::traits::ConstU32<1000>;
	// TODO FIXME BEFORE 2.1.0: see https://github.com/sigurpol/runtimes/pull/5
	type ReserveData = ();
	#[cfg(feature = "runtime-benchmarks")]
	type BenchmarkHelper = ();
}

// Allow Freezes for the `Assets` pallet.
pub type AssetsFreezerInstance = pallet_assets_freezer::Instance1;
impl pallet_assets_freezer::Config<AssetsFreezerInstance> for Runtime {
	type RuntimeFreezeReason = RuntimeFreezeReason;
	type RuntimeEvent = RuntimeEvent;
}

// Allow Holds for the `Assets` pallet.
pub type AssetsHolderInstance = pallet_assets_holder::Instance1;
impl pallet_assets_holder::Config<AssetsHolderInstance> for Runtime {
	type RuntimeHoldReason = RuntimeHoldReason;
	type RuntimeEvent = RuntimeEvent;
}

parameter_types! {
	// we just reuse the same deposits
	pub const ForeignAssetsAssetDeposit: Balance = AssetDeposit::get();
	pub const ForeignAssetsAssetAccountDeposit: Balance = AssetAccountDeposit::get();
	pub const ForeignAssetsAssetsStringLimit: u32 = AssetsStringLimit::get();
	pub const ForeignAssetsMetadataDepositBase: Balance = MetadataDepositBase::get();
	pub const ForeignAssetsMetadataDepositPerByte: Balance = MetadataDepositPerByte::get();
}

/// Assets managed by some foreign location.
///
/// Note: we do not declare a `ForeignAssetsCall` type, as this type is used in proxy definitions.
/// We assume that a foreign location would not want to set an individual, local account as a proxy
/// for the issuance of their assets. This issuance should be managed by the foreign location's
/// governance.
pub type ForeignAssetsInstance = pallet_assets::Instance2;
impl pallet_assets::Config<ForeignAssetsInstance> for Runtime {
	type RuntimeEvent = RuntimeEvent;
	type Balance = Balance;
	type AssetId = Location;
	type AssetIdParameter = Location;
	type Currency = Balances;
	type CreateOrigin = ForeignCreators<
		(
			FromSiblingParachain<parachain_info::Pallet<Runtime>, Location>,
			FromNetwork<
				xcm_config::UniversalLocation,
				xcm_config::bridging::to_ethereum::EthereumNetwork,
				Location,
			>,
			xcm_config::bridging::to_kusama::KusamaAssetFromAssetHubKusama,
		),
		LocationToAccountId,
		AccountId,
		Location,
	>;
	type ForceOrigin = AssetsForceOrigin;
	type AssetDeposit = ForeignAssetsAssetDeposit;
	type MetadataDepositBase = ForeignAssetsMetadataDepositBase;
	type MetadataDepositPerByte = ForeignAssetsMetadataDepositPerByte;
	type ApprovalDeposit = ExistentialDeposit;
	type StringLimit = ForeignAssetsAssetsStringLimit;
	type Freezer = ();
	type Holder = ();
	type Extra = ();
	type WeightInfo = weights::pallet_assets_foreign::WeightInfo<Runtime>;
	type CallbackHandle = ();
	type AssetIdAllocator = ();
	type AssetAccountDeposit = ForeignAssetsAssetAccountDeposit;
	type RemoveItemsLimit = frame_support::traits::ConstU32<1000>;
	type ReserveData = ForeignAssetReserveData;
	#[cfg(feature = "runtime-benchmarks")]
	type BenchmarkHelper = assets_common::benchmarks::LocationAssetsBenchmarkHelper;
}

parameter_types! {
	// One storage item; key size is 32; value is size 4+4+16+32 bytes = 56 bytes.
	pub const MultisigDepositBase: Balance = system_para_deposit(1, 88);
	// Additional storage item size of 32 bytes.
	pub const MultisigDepositFactor: Balance = system_para_deposit(0, 32);
	pub const MaxSignatories: u32 = 100;
}

impl pallet_multisig::Config for Runtime {
	type RuntimeEvent = RuntimeEvent;
	type RuntimeCall = RuntimeCall;
	type Currency = Balances;
	type DepositBase = MultisigDepositBase;
	type DepositFactor = MultisigDepositFactor;
	type MaxSignatories = MaxSignatories;
	type WeightInfo = weights::pallet_multisig::WeightInfo<Runtime>;
	type BlockNumberProvider = System;
}

impl pallet_utility::Config for Runtime {
	type RuntimeEvent = RuntimeEvent;
	type RuntimeCall = RuntimeCall;
	type PalletsOrigin = OriginCaller;
	type WeightInfo = weights::pallet_utility::WeightInfo<Runtime>;
}

#[cfg(feature = "runtime-benchmarks")]
pub struct VerifySignatureBenchmarkHelper;
#[cfg(feature = "runtime-benchmarks")]
impl pallet_verify_signature::BenchmarkHelper<MultiSignature, AccountId>
	for VerifySignatureBenchmarkHelper
{
	fn create_signature(_entropy: &[u8], msg: &[u8]) -> (MultiSignature, AccountId) {
		use sp_io::crypto::{sr25519_generate, sr25519_sign};
		use sp_runtime::traits::IdentifyAccount;
		let public = sr25519_generate(0.into(), None);
		let who_account: AccountId = MultiSigner::Sr25519(public).into_account();
		let signature = MultiSignature::Sr25519(sr25519_sign(0.into(), &public, msg).unwrap());
		(signature, who_account)
	}
}

impl pallet_verify_signature::Config for Runtime {
	type Signature = MultiSignature;
	type AccountIdentifier = MultiSigner;
	type WeightInfo = weights::pallet_verify_signature::WeightInfo<Runtime>;
	#[cfg(feature = "runtime-benchmarks")]
	type BenchmarkHelper = VerifySignatureBenchmarkHelper;
}

parameter_types! {
	/// Deposit for an index in the indices pallet.
	///
	/// 32 bytes for the account ID and 16 for the deposit. We cannot use `max_encoded_len` since it
	/// is not const.
	pub const IndexDeposit: Balance = system_para_deposit(1, 32 + 16);
}

impl pallet_indices::Config for Runtime {
	type AccountIndex = AccountIndex;
	type Currency = Balances;
	type Deposit = IndexDeposit;
	type RuntimeEvent = RuntimeEvent;
	type WeightInfo = weights::pallet_indices::WeightInfo<Runtime>;
}

parameter_types! {
	// One storage item; key size 32, value size 8; .
	pub const ProxyDepositBase: Balance = system_para_deposit(1, 40);
	// Additional storage item size of 33 bytes.
	pub const ProxyDepositFactor: Balance = system_para_deposit(0, 33);
	pub const MaxProxies: u16 = 32;
	// One storage item; key size 32, value size 16
	pub const AnnouncementDepositBase: Balance = system_para_deposit(1, 48);
	pub const AnnouncementDepositFactor: Balance = system_para_deposit(0, 66);
	pub const MaxPending: u16 = 32;
}

/// The type used to represent the kinds of proxying allowed.
#[derive(
	Copy,
	Clone,
	Eq,
	Default,
	PartialEq,
	Ord,
	PartialOrd,
	Encode,
	Decode,
	DecodeWithMemTracking,
	Debug,
	MaxEncodedLen,
	scale_info::TypeInfo,
)]
pub enum ProxyType {
	/// Fully permissioned proxy. Can execute any call on behalf of _proxied_.
	#[default]
	Any,
	/// Can execute any call that does not transfer funds or assets.
	NonTransfer,
	/// Proxy with the ability to reject time-delay proxy announcements.
	CancelProxy,
	/// Assets proxy. Can execute any call from `assets`, **including asset transfers**.
	Assets,
	/// Owner proxy. Can execute calls related to asset ownership.
	AssetOwner,
	/// Asset manager. Can execute calls related to asset management.
	AssetManager,
	/// Collator selection proxy. Can execute calls related to collator selection mechanism.
	Collator,

	// New variants introduced by the Asset Hub Migration from the Relay Chain.
	/// Allow to do governance.
	///
	/// Contains pallets `Treasury`, `Bounties`, `Utility`, `ChildBounties`, `ConvictionVoting`,
	/// `Referenda` and `Whitelist`.
	Governance,
	/// Allows access to staking related calls.
	///
	/// Contains the `Staking`, `StakingRcClient`, `Session`, `Utility`, `VoterList`,
	/// `NominationPools` pallets.
	Staking,
	/// Allows access to nomination pools related calls.
	///
	/// Contains the `NominationPools` and `Utility` pallets.
	NominationPools,
	/// To be used with the remote proxy pallet to manage parachain lease auctions on the relay.
	///
	/// This variant cannot do anything on Asset Hub itself.
	Auction,
	/// To be used with the remote proxy pallet to manage parachain registration on the relay.
	///
	/// This variant cannot do anything on Asset Hub itself.
	ParaRegistration,
	/// Operator proxy for validators. Can perform operational tasks: validating, chilling,
	/// kicking, and managing session keys. Cannot bond/unbond funds, change reward
	/// destinations, or nominate.
	///
	/// Contains `Staking` (validate, chill, kick), `StakingRcClient` (set_keys, purge_keys),
	/// and `Utility` batching calls (batch, batch_all, force_batch).
	StakingOperator,
	/// Sudo-capable proxy whose one restriction is that it can never change or remove the sudo
	/// key (directly or via any nesting wrapper). Intended for automations that need `sudo`
	/// access: if the proxy key leaks, the sudo account itself stays recoverable. See
	/// `call_can_change_sudo` for the exact set of forbidden calls.
	///
	/// The index is padded well above the contiguous range so upstream can keep appending proxy
	/// types without colliding with this Paseo-specific variant.
	SafeSudo = 100,
}
impl InstanceFilter<RuntimeCall> for ProxyType {
	fn filter(&self, c: &RuntimeCall) -> bool {
		match self {
			ProxyType::Any => true,
			ProxyType::Auction => false, // Only for remote proxy
			ProxyType::NonTransfer => matches!(
				c,
				RuntimeCall::System(..) |
				RuntimeCall::Scheduler(..) |
				// Not on AH RuntimeCall::Babe(..) |
				RuntimeCall::Timestamp(..) |
				RuntimeCall::CollatorSelection(..) |
				RuntimeCall::Indices(pallet_indices::Call::claim{..}) |
				RuntimeCall::Indices(pallet_indices::Call::free{..}) |
				RuntimeCall::Indices(pallet_indices::Call::freeze{..}) |
				// Specifically omitting Indices `transfer`, `force_transfer`
				// Specifically omitting the entire Balances pallet
				RuntimeCall::Staking(..) |
				RuntimeCall::StakingRcClient(..) |
				RuntimeCall::Session(..) |
				// Not on AH RuntimeCall::Grandpa(..) |
				RuntimeCall::Treasury(..) |
				RuntimeCall::Bounties(..) |
				RuntimeCall::ChildBounties(..) |
				RuntimeCall::MultiAssetBounties(..) |
				RuntimeCall::ConvictionVoting(..) |
				RuntimeCall::Referenda(..) |
				RuntimeCall::Whitelist(..) |
				RuntimeCall::Claims(..) |
				RuntimeCall::Vesting(pallet_vesting::Call::vest{..}) |
				RuntimeCall::Vesting(pallet_vesting::Call::vest_other{..}) |
				// Specifically omitting Vesting `vested_transfer`, and `force_vested_transfer`
				RuntimeCall::Utility(..) |
				RuntimeCall::Proxy(..) |
				RuntimeCall::Multisig(..) |
				// Not on AH RuntimeCall::Registrar(paras_registrar::Call::register {..}) |
				// Not on AH RuntimeCall::Registrar(paras_registrar::Call::deregister {..}) |
				// Not on AH RuntimeCall::Registrar(paras_registrar::Call::reserve {..}) |
				// Not on AH RuntimeCall::Crowdloan(..) |
				// Not on AH RuntimeCall::Slots(..) |
				// Not on AH RuntimeCall::Auctions(..) |
				RuntimeCall::VoterList(..) |
				RuntimeCall::NominationPools(..) // Not on AH RuntimeCall::FastUnstake(..)
			),
			ProxyType::Governance => matches!(
				c,
				RuntimeCall::Treasury(..) |
					RuntimeCall::Bounties(..) |
					RuntimeCall::Utility(..) |
					RuntimeCall::ChildBounties(..) |
					RuntimeCall::MultiAssetBounties(..) |
					RuntimeCall::ConvictionVoting(..) |
					RuntimeCall::Referenda(..) |
					RuntimeCall::Whitelist(..)
			),
			ProxyType::Staking => matches!(
				c,
				RuntimeCall::Staking(..) |
					RuntimeCall::StakingRcClient(..) |
					RuntimeCall::Session(..) |
					RuntimeCall::Utility(..) |
					// Not on AH RuntimeCall::FastUnstake(..) |
					RuntimeCall::VoterList(..) |
					RuntimeCall::NominationPools(..) |
					RuntimeCall::Proxy(pallet_proxy::Call::add_proxy {
						proxy_type: ProxyType::StakingOperator,
						..
					}) | RuntimeCall::Proxy(pallet_proxy::Call::remove_proxy {
						proxy_type: ProxyType::StakingOperator,
						..
					})
			),
			ProxyType::StakingOperator => matches!(
				c,
				RuntimeCall::Staking(pallet_staking_async::Call::validate { .. }) |
					RuntimeCall::Staking(pallet_staking_async::Call::chill { .. }) |
					RuntimeCall::Staking(pallet_staking_async::Call::kick { .. }) |
					RuntimeCall::StakingRcClient(
						pallet_staking_async_rc_client::Call::set_keys { .. }
					) | RuntimeCall::StakingRcClient(
					pallet_staking_async_rc_client::Call::purge_keys { .. }
				) | RuntimeCall::Utility(pallet_utility::Call::batch { .. }) |
					RuntimeCall::Utility(pallet_utility::Call::batch_all { .. }) |
					RuntimeCall::Utility(pallet_utility::Call::force_batch { .. })
			),
			ProxyType::NominationPools => {
				matches!(c, RuntimeCall::NominationPools(..) | RuntimeCall::Utility(..))
			},
			ProxyType::CancelProxy => {
				matches!(
					c,
					RuntimeCall::Proxy(pallet_proxy::Call::reject_announcement { .. }) |
						RuntimeCall::Utility { .. } |
						RuntimeCall::Multisig { .. }
				)
			},
			ProxyType::ParaRegistration => false, // Only for remote proxy
			// AH specific proxy types that are not on the Relay:
			ProxyType::Assets => {
				matches!(
					c,
					RuntimeCall::Assets { .. } |
						RuntimeCall::Utility { .. } |
						RuntimeCall::Multisig { .. } |
						RuntimeCall::Nfts { .. } |
						RuntimeCall::Uniques { .. }
				)
			},
			ProxyType::AssetOwner => matches!(
				c,
				RuntimeCall::Assets(TrustBackedAssetsCall::create { .. }) |
					RuntimeCall::Assets(TrustBackedAssetsCall::start_destroy { .. }) |
					RuntimeCall::Assets(TrustBackedAssetsCall::destroy_accounts { .. }) |
					RuntimeCall::Assets(TrustBackedAssetsCall::destroy_approvals { .. }) |
					RuntimeCall::Assets(TrustBackedAssetsCall::finish_destroy { .. }) |
					RuntimeCall::Assets(TrustBackedAssetsCall::transfer_ownership { .. }) |
					RuntimeCall::Assets(TrustBackedAssetsCall::set_team { .. }) |
					RuntimeCall::Assets(TrustBackedAssetsCall::set_metadata { .. }) |
					RuntimeCall::Assets(TrustBackedAssetsCall::clear_metadata { .. }) |
					RuntimeCall::Assets(TrustBackedAssetsCall::set_min_balance { .. }) |
					RuntimeCall::Nfts(pallet_nfts::Call::create { .. }) |
					RuntimeCall::Nfts(pallet_nfts::Call::destroy { .. }) |
					RuntimeCall::Nfts(pallet_nfts::Call::redeposit { .. }) |
					RuntimeCall::Nfts(pallet_nfts::Call::transfer_ownership { .. }) |
					RuntimeCall::Nfts(pallet_nfts::Call::set_team { .. }) |
					RuntimeCall::Nfts(pallet_nfts::Call::set_collection_max_supply { .. }) |
					RuntimeCall::Nfts(pallet_nfts::Call::lock_collection { .. }) |
					RuntimeCall::Uniques(pallet_uniques::Call::create { .. }) |
					RuntimeCall::Uniques(pallet_uniques::Call::destroy { .. }) |
					RuntimeCall::Uniques(pallet_uniques::Call::transfer_ownership { .. }) |
					RuntimeCall::Uniques(pallet_uniques::Call::set_team { .. }) |
					RuntimeCall::Uniques(pallet_uniques::Call::set_metadata { .. }) |
					RuntimeCall::Uniques(pallet_uniques::Call::set_attribute { .. }) |
					RuntimeCall::Uniques(pallet_uniques::Call::set_collection_metadata { .. }) |
					RuntimeCall::Uniques(pallet_uniques::Call::clear_metadata { .. }) |
					RuntimeCall::Uniques(pallet_uniques::Call::clear_attribute { .. }) |
					RuntimeCall::Uniques(pallet_uniques::Call::clear_collection_metadata { .. }) |
					RuntimeCall::Uniques(pallet_uniques::Call::set_collection_max_supply { .. }) |
					RuntimeCall::Utility { .. } |
					RuntimeCall::Multisig { .. }
			),
			ProxyType::AssetManager => matches!(
				c,
				RuntimeCall::Assets(TrustBackedAssetsCall::mint { .. }) |
					RuntimeCall::Assets(TrustBackedAssetsCall::burn { .. }) |
					RuntimeCall::Assets(TrustBackedAssetsCall::freeze { .. }) |
					RuntimeCall::Assets(TrustBackedAssetsCall::block { .. }) |
					RuntimeCall::Assets(TrustBackedAssetsCall::thaw { .. }) |
					RuntimeCall::Assets(TrustBackedAssetsCall::freeze_asset { .. }) |
					RuntimeCall::Assets(TrustBackedAssetsCall::thaw_asset { .. }) |
					RuntimeCall::Assets(TrustBackedAssetsCall::touch_other { .. }) |
					RuntimeCall::Assets(TrustBackedAssetsCall::refund_other { .. }) |
					RuntimeCall::Nfts(pallet_nfts::Call::force_mint { .. }) |
					RuntimeCall::Nfts(pallet_nfts::Call::update_mint_settings { .. }) |
					RuntimeCall::Nfts(pallet_nfts::Call::mint_pre_signed { .. }) |
					RuntimeCall::Nfts(pallet_nfts::Call::set_attributes_pre_signed { .. }) |
					RuntimeCall::Nfts(pallet_nfts::Call::lock_item_transfer { .. }) |
					RuntimeCall::Nfts(pallet_nfts::Call::unlock_item_transfer { .. }) |
					RuntimeCall::Nfts(pallet_nfts::Call::lock_item_properties { .. }) |
					RuntimeCall::Nfts(pallet_nfts::Call::set_metadata { .. }) |
					RuntimeCall::Nfts(pallet_nfts::Call::clear_metadata { .. }) |
					RuntimeCall::Nfts(pallet_nfts::Call::set_collection_metadata { .. }) |
					RuntimeCall::Nfts(pallet_nfts::Call::clear_collection_metadata { .. }) |
					RuntimeCall::Uniques(pallet_uniques::Call::mint { .. }) |
					RuntimeCall::Uniques(pallet_uniques::Call::burn { .. }) |
					RuntimeCall::Uniques(pallet_uniques::Call::freeze { .. }) |
					RuntimeCall::Uniques(pallet_uniques::Call::thaw { .. }) |
					RuntimeCall::Uniques(pallet_uniques::Call::freeze_collection { .. }) |
					RuntimeCall::Uniques(pallet_uniques::Call::thaw_collection { .. }) |
					RuntimeCall::Utility { .. } |
					RuntimeCall::Multisig { .. }
			),
			ProxyType::Collator => matches!(
				c,
				RuntimeCall::CollatorSelection { .. } |
					RuntimeCall::Utility { .. } |
					RuntimeCall::Multisig { .. }
			),
			// Behaves like `Any`, except it can never change or remove the sudo key (directly
			// or via any nesting wrapper). See `call_can_change_sudo`.
			ProxyType::SafeSudo => !call_can_change_sudo(c),
		}
	}

	fn is_superset(&self, o: &Self) -> bool {
		match (self, o) {
			(x, y) if x == y => true,
			(ProxyType::Any, _) => true,
			(_, ProxyType::Any) => false,
			(ProxyType::Assets, ProxyType::AssetOwner) => true,
			(ProxyType::Assets, ProxyType::AssetManager) => true,
			(ProxyType::Staking, ProxyType::StakingOperator) => true,
			// Only list proxy types whose calls are all allowed by `NonTransfer`.
			// `SafeSudo` is left out on purpose: it can drive sudo, which `NonTransfer` cannot.
			(
				ProxyType::NonTransfer,
				ProxyType::CancelProxy |
				ProxyType::Collator |
				ProxyType::Governance |
				ProxyType::Staking |
				ProxyType::StakingOperator |
				ProxyType::NominationPools |
				ProxyType::Auction |
				ProxyType::ParaRegistration,
			) => true,
			_ => false,
		}
	}
}

paseo_runtime_constants::impl_call_can_change_sudo!(RuntimeCall, block = [Scheduler, Preimage]);

impl pallet_proxy::Config for Runtime {
	type RuntimeEvent = RuntimeEvent;
	type RuntimeCall = RuntimeCall;
	type Currency = Balances;
	type ProxyType = ProxyType;
	type ProxyDepositBase = ProxyDepositBase;
	type ProxyDepositFactor = ProxyDepositFactor;
	type MaxProxies = MaxProxies;
	type WeightInfo = weights::pallet_proxy::WeightInfo<Runtime>;
	type MaxPending = MaxPending;
	type CallHasher = BlakeTwo256;
	type AnnouncementDepositBase = AnnouncementDepositBase;
	type AnnouncementDepositFactor = AnnouncementDepositFactor;
	type BlockNumberProvider = RelaychainDataProvider<Runtime>;
}

parameter_types! {
	pub const ReservedXcmpWeight: Weight = MAXIMUM_BLOCK_WEIGHT.saturating_div(4);
	pub const ReservedDmpWeight: Weight = MAXIMUM_BLOCK_WEIGHT.saturating_div(4);
	pub const RelayOrigin: AggregateMessageOrigin = AggregateMessageOrigin::Parent;
}

/// PASEO-LOCAL OVERRIDE, pinned to 0.
///
/// `system_parachains_constants::paseo::consensus::elastic_scaling::RELAY_PARENT_OFFSET` is 1.
/// Building one relay block behind makes the collator request **claim queue offset 2**
/// (`relay_parent_offset + 1`), and enacting spec 2_005_000 on people-paseo froze the chain: the
/// collator could not get a candidate backed and fell back to building on the last finalized
/// block, where `cumulus-pallet-parachain-system` panics with
/// `assertion failed: Only 1 is supported as valid claim queue offset -- left: 2, right: 1`.
///
/// Every other Paseo system parachain -- bulletin, coretime, collectives, bridge-hub -- already
/// declares `RelayParentOffset = ConstU32<0>`, and bulletin took the same v2.5.0 release cleanly
/// with offset 0. people-paseo and asset-hub-paseo were the only two on offset 1.
///
/// This pins both to 0 so they match the configuration that is known to work against the live
/// Paseo relay. Revisit only alongside a relay-side change, and re-test on a fork whose relay
/// matches production.
const RELAY_PARENT_OFFSET: u32 = 0;

impl cumulus_pallet_parachain_system::Config for Runtime {
	type RuntimeEvent = RuntimeEvent;
	type OnSystemEvent = ();
	type SelfParaId = parachain_info::Pallet<Runtime>;
	type DmpQueue = frame_support::traits::EnqueueWithOrigin<MessageQueue, RelayOrigin>;
	type ReservedDmpWeight = ReservedDmpWeight;
	type OutboundXcmpMessageSource = XcmpQueue;
	type XcmpMessageHandler = XcmpQueue;
	type ReservedXcmpWeight = ReservedXcmpWeight;
	type CheckAssociatedRelayNumber = AnyRelayNumber;
	type ConsensusHook = ConsensusHook;
	type WeightInfo = weights::cumulus_pallet_parachain_system::WeightInfo<Runtime>;
	type RelayParentOffset = ConstU32<RELAY_PARENT_OFFSET>;
	type SchedulingSignatureVerifier = ();
}

type ConsensusHook = cumulus_pallet_aura_ext::FixedVelocityConsensusHook<
	Runtime,
	RELAY_CHAIN_SLOT_DURATION_MILLIS,
	BLOCK_PROCESSING_VELOCITY,
	UNINCLUDED_SEGMENT_CAPACITY,
>;

impl parachain_info::Config for Runtime {}

impl pallet_message_queue::Config for Runtime {
	type RuntimeEvent = RuntimeEvent;
	type WeightInfo = weights::pallet_message_queue::WeightInfo<Runtime>;
	#[cfg(feature = "runtime-benchmarks")]
	type MessageProcessor = pallet_message_queue::mock_helpers::NoopMessageProcessor<
		cumulus_primitives_core::AggregateMessageOrigin,
	>;
	#[cfg(not(feature = "runtime-benchmarks"))]
	type MessageProcessor = xcm_builder::ProcessXcmMessage<
		AggregateMessageOrigin,
		xcm_executor::XcmExecutor<xcm_config::XcmConfig>,
		RuntimeCall,
	>;
	type Size = u32;
	// The XCMP queue pallet is only ever able to handle the `Sibling(ParaId)` origin:
	type QueueChangeHandler = NarrowOriginToSibling<XcmpQueue>;
	type QueuePausedQuery = NarrowOriginToSibling<XcmpQueue>;
	type HeapSize = sp_core::ConstU32<{ 64 * 1024 }>;
	type MaxStale = sp_core::ConstU32<8>;
	type ServiceWeight = dynamic_params::message_queue::MaxOnInitWeight;
	type IdleMaxServiceWeight = dynamic_params::message_queue::MaxOnIdleWeight;
}

impl cumulus_pallet_aura_ext::Config for Runtime {}

parameter_types! {
	/// The asset ID for the asset that we use to pay for message delivery fees.
	pub FeeAssetId: AssetId = AssetId(xcm_config::DotLocation::get());
	/// The base fee for the message delivery fees.
	pub const ToSiblingBaseDeliveryFee: u128 = CENTS.saturating_mul(3);
	pub const ToParentBaseDeliveryFee: u128 = CENTS.saturating_mul(3);
}

pub type PriceForSiblingParachainDelivery = polkadot_runtime_common::xcm_sender::ExponentialPrice<
	FeeAssetId,
	ToSiblingBaseDeliveryFee,
	TransactionByteFee,
	XcmpQueue,
>;
pub type PriceForParentDelivery = polkadot_runtime_common::xcm_sender::ExponentialPrice<
	FeeAssetId,
	ToParentBaseDeliveryFee,
	TransactionByteFee,
	ParachainSystem,
>;

impl cumulus_pallet_xcmp_queue::Config for Runtime {
	type WeightInfo = weights::cumulus_pallet_xcmp_queue::WeightInfo<Runtime>;
	type RuntimeEvent = RuntimeEvent;
	type ChannelInfo = ParachainSystem;
	type VersionWrapper = PolkadotXcm;
	// Enqueue XCMP messages from siblings for later processing.
	type XcmpQueue = TransformOrigin<MessageQueue, AggregateMessageOrigin, ParaId, ParaIdToSibling>;
	type MaxActiveOutboundChannels = ConstU32<128>;
	// Most on-chain HRMP channels are configured to use 102400 bytes of max message size, so we
	// need to set the page size larger than that until we reduce the channel size on-chain.
	type MaxPageSize = ConstU32<{ 103 * 1024 }>;
	type MaxInboundSuspended = sp_core::ConstU32<1_000>;
	type ControllerOrigin = EnsureRoot<AccountId>;
	type ControllerOriginConverter = XcmOriginToTransactDispatchOrigin;
	type PriceForSiblingDelivery = PriceForSiblingParachainDelivery;
}

impl cumulus_pallet_xcmp_queue::migration::v5::V5Config for Runtime {
	// This must be the same as the `ChannelInfo` from the `Config`:
	type ChannelList = ParachainSystem;
}

parameter_types! {
	pub const Period: u32 = 6 * HOURS;
	pub const Offset: u32 = 0;
	/// One `NextKeys` entry plus one `KeyOwner` entry per session key.
	pub SessionKeyDeposit: Balance = system_para_deposit(1, SessionKeys::max_encoded_len() as u32)
		.saturating_add(system_para_deposit(
			<SessionKeys as sp_runtime::traits::OpaqueKeys>::key_ids().len() as u32,
			<Runtime as pallet_session::Config>::ValidatorId::max_encoded_len() as u32,
		));
}

impl pallet_session::Config for Runtime {
	type Currency = Balances;
	type KeyDeposit = SessionKeyDeposit;
	type RuntimeEvent = RuntimeEvent;
	type ValidatorId = <Self as frame_system::Config>::AccountId;
	// we don't have stash and controller, thus we don't need the convert as well.
	type ValidatorIdOf = pallet_collator_selection::IdentityCollator;
	type ShouldEndSession = pallet_session::PeriodicSessions<Period, Offset>;
	type NextSessionRotation = pallet_session::PeriodicSessions<Period, Offset>;
	type SessionManager = CollatorSelection;
	// Essentially just Aura, but let's be pedantic.
	type SessionHandler = <SessionKeys as sp_runtime::traits::OpaqueKeys>::KeyTypeIdProviders;
	type Keys = SessionKeys;
	type WeightInfo = weights::pallet_session::WeightInfo<Runtime>;
	type DisablingStrategy = ();
}

impl pallet_aura::Config for Runtime {
	type AuthorityId = AuraId;
	type DisabledValidators = ();
	type MaxAuthorities = ConstU32<100_000>;
	type AllowMultipleBlocksPerSlot = ConstBool<true>;
	type SlotDuration = ConstU64<SLOT_DURATION>;
}

parameter_types! {
	pub const PotId: PalletId = PalletId(*b"PotStake");
	pub const SessionLength: BlockNumber = 6 * HOURS;
	// `StakingAdmin` pluralistic body.
	pub const StakingAdminBodyId: BodyId = BodyId::Defense;
}

/// We allow root and the `StakingAdmin` to execute privileged collator selection operations.
pub type CollatorSelectionUpdateOrigin = EitherOfDiverse<
	EnsureRoot<AccountId>,
	EitherOfDiverse<
		// Allow StakingAdmin from OpenGov on RC
		EnsureXcm<IsVoiceOfBody<RelayChainLocation, StakingAdminBodyId>>,
		// Allow StakingAdmin from OpenGov on AH (local)
		StakingAdmin,
	>,
>;

impl pallet_collator_selection::Config for Runtime {
	type RuntimeEvent = RuntimeEvent;
	type Currency = Balances;
	type UpdateOrigin = CollatorSelectionUpdateOrigin;
	type PotId = PotId;
	type MaxCandidates = ConstU32<100>;
	type MinEligibleCollators = ConstU32<4>;
	type MaxInvulnerables = ConstU32<20>;
	// should be a multiple of session or things will get inconsistent
	type KickThreshold = Period;
	type ValidatorId = <Self as frame_system::Config>::AccountId;
	type ValidatorIdOf = pallet_collator_selection::IdentityCollator;
	type ValidatorRegistration = Session;
	type WeightInfo = weights::pallet_collator_selection::WeightInfo<Runtime>;
}

impl pallet_asset_conversion_tx_payment::Config for Runtime {
	type RuntimeEvent = RuntimeEvent;
	type AssetId = Location;
	type OnChargeAssetTransaction = pallet_asset_conversion_tx_payment::SwapAssetAdapter<
		DotLocation,
		NativeAndAssets,
		AssetConversion,
		ResolveAssetTo<staking::DapStagingAccount, NativeAndAssets>,
	>;
	type WeightInfo = weights::pallet_asset_conversion_tx_payment::WeightInfo<Self>;
	#[cfg(feature = "runtime-benchmarks")]
	type BenchmarkHelper = AssetConversionTxHelper;
}

impl pallet_sudo::Config for Runtime {
	type RuntimeEvent = RuntimeEvent;
	type RuntimeCall = RuntimeCall;
	type WeightInfo = weights::pallet_sudo::WeightInfo<Runtime>;
}

parameter_types! {
	pub const UniquesCollectionDeposit: Balance = 10 * UNITS; // 10 UNIT deposit to create uniques class
	pub const UniquesItemDeposit: Balance = UNITS / 100; // 1 / 100 UNIT deposit to create uniques instance
	pub const UniquesMetadataDepositBase: Balance = system_para_deposit(1, 129);
	pub const UniquesAttributeDepositBase: Balance = system_para_deposit(1, 0);
	pub const UniquesDepositPerByte: Balance = system_para_deposit(0, 1);
}

impl pallet_uniques::Config for Runtime {
	type RuntimeEvent = RuntimeEvent;
	type CollectionId = u32;
	type ItemId = u32;
	type Currency = Balances;
	type ForceOrigin = AssetsForceOrigin;
	type CollectionDeposit = UniquesCollectionDeposit;
	type ItemDeposit = UniquesItemDeposit;
	type MetadataDepositBase = UniquesMetadataDepositBase;
	type AttributeDepositBase = UniquesAttributeDepositBase;
	type DepositPerByte = UniquesDepositPerByte;
	type StringLimit = ConstU32<128>;
	type KeyLimit = ConstU32<32>; // Max 32 bytes per key
	type ValueLimit = ConstU32<64>; // Max 64 bytes per value
	type WeightInfo = weights::pallet_uniques::WeightInfo<Runtime>;
	#[cfg(feature = "runtime-benchmarks")]
	type Helper = ();
	type CreateOrigin = AsEnsureOriginWithArg<EnsureSigned<AccountId>>;
	type Locker = ();
}

parameter_types! {
	pub NftsPalletFeatures: PalletFeatures = PalletFeatures::all_enabled();
	pub const NftsMaxDeadlineDuration: BlockNumber = 12 * 30 * RC_DAYS;
	// re-use the Uniques deposits
	pub const NftsCollectionDeposit: Balance = system_para_deposit(1, 130);
	pub const NftsItemDeposit: Balance = system_para_deposit(1, 164) / 40;
	pub const NftsMetadataDepositBase: Balance = system_para_deposit(1, 129) / 10;
	pub const NftsAttributeDepositBase: Balance = system_para_deposit(1, 0) / 10;
	pub const NftsDepositPerByte: Balance = system_para_deposit(0, 1);
}

impl pallet_nfts::Config for Runtime {
	type RuntimeEvent = RuntimeEvent;
	type CollectionId = u32;
	type ItemId = u32;
	type Currency = Balances;
	type CreateOrigin = AsEnsureOriginWithArg<EnsureSigned<AccountId>>;
	type ForceOrigin = AssetsForceOrigin;
	type Locker = ();
	type CollectionDeposit = NftsCollectionDeposit;
	type ItemDeposit = NftsItemDeposit;
	type MetadataDepositBase = NftsMetadataDepositBase;
	type AttributeDepositBase = NftsAttributeDepositBase;
	type DepositPerByte = NftsDepositPerByte;
	type StringLimit = ConstU32<256>;
	type KeyLimit = ConstU32<64>;
	type ValueLimit = ConstU32<256>;
	type ApprovalsLimit = ConstU32<20>;
	type ItemAttributesApprovalsLimit = ConstU32<30>;
	type MaxTips = ConstU32<10>;
	type MaxDeadlineDuration = NftsMaxDeadlineDuration;
	type MaxAttributesPerCall = ConstU32<10>;
	type Features = NftsPalletFeatures;
	type OffchainSignature = Signature;
	type OffchainPublic = <Signature as Verify>::Signer;
	type WeightInfo = weights::pallet_nfts::WeightInfo<Runtime>;
	#[cfg(feature = "runtime-benchmarks")]
	type Helper = ();
	type BlockNumberProvider = RelaychainDataProvider<Runtime>;
}

/// XCM router instance to BridgeHub with bridging capabilities for `Kusama` global
/// consensus with dynamic fees and back-pressure.
pub type ToKusamaXcmRouterInstance = pallet_xcm_bridge_hub_router::Instance1;
impl pallet_xcm_bridge_hub_router::Config<ToKusamaXcmRouterInstance> for Runtime {
	type RuntimeEvent = RuntimeEvent;
	type WeightInfo = weights::pallet_xcm_bridge_hub_router::WeightInfo<Runtime>;

	type UniversalLocation = xcm_config::UniversalLocation;
	type BridgedNetworkId = xcm_config::bridging::to_kusama::KusamaNetwork;
	type Bridges = xcm_config::bridging::NetworkExportTable;
	type DestinationVersion = PolkadotXcm;

	type SiblingBridgeHubLocation = xcm_config::bridging::SiblingBridgeHub;
	type BridgeHubOrigin =
		EitherOfDiverse<EnsureRoot<AccountId>, EnsureXcm<Equals<Self::SiblingBridgeHubLocation>>>;
	type ToBridgeHubSender = XcmpQueue;

	type ByteFee = xcm_config::bridging::XcmBridgeHubRouterByteFee;
	type FeeAsset = xcm_config::bridging::XcmBridgeHubRouterFeeAssetId;
	type LocalXcmChannelManager =
		cumulus_pallet_xcmp_queue::bridging::InAndOutXcmpChannelStatusProvider<Runtime>;
	type UnpaidExport = frame_support::traits::ConstBool<true>;
}

pub type PoolAssetsInstance = pallet_assets::Instance3;
impl pallet_assets::Config<PoolAssetsInstance> for Runtime {
	type RuntimeEvent = RuntimeEvent;
	type Balance = Balance;
	type RemoveItemsLimit = ConstU32<1000>;
	type AssetId = u32;
	type AssetIdParameter = u32;
	type Currency = Balances;
	type CreateOrigin = NeverEnsureOrigin<AccountId>;
	type ForceOrigin = AssetsForceOrigin;
	type AssetDeposit = ConstU128<0>;
	type AssetAccountDeposit = AssetAccountDeposit;
	type MetadataDepositBase = ConstU128<0>;
	type MetadataDepositPerByte = ConstU128<0>;
	type ApprovalDeposit = ExistentialDeposit;
	type StringLimit = ConstU32<50>;
	type Freezer = ();
	type Holder = ();
	type Extra = ();
	type CallbackHandle = Erc20TransferLogsCallback<
		Runtime,
		InlineIdConfig<{ POOL_ASSETS_PRECOMPILE }>,
		PoolAssetsInstance,
	>;
	type AssetIdAllocator = ();
	type WeightInfo = weights::pallet_assets_pool::WeightInfo<Runtime>;
	// TODO FIXME BEFORE 2.1.0: see https://github.com/sigurpol/runtimes/pull/5
	type ReserveData = ();
	#[cfg(feature = "runtime-benchmarks")]
	type BenchmarkHelper = ();
}

/// Union fungibles implementation for `Assets`` and `ForeignAssets`.
pub type LocalAndForeignAssets = fungibles::UnionOf<
	Assets,
	ForeignAssets,
	LocalFromLeft<
		AssetIdForTrustBackedAssetsConvert<TrustBackedAssetsPalletLocation, Location>,
		AssetIdForTrustBackedAssets,
		Location,
	>,
	Location,
	AccountId,
>;

/// Union fungibles implementation for [`LocalAndForeignAssets`] and `Balances`.
pub type NativeAndAssets = fungible::UnionOf<
	Balances,
	LocalAndForeignAssets,
	TargetFromLeft<DotLocation, Location>,
	Location,
	AccountId,
>;

parameter_types! {
	pub const AssetConversionPalletId: PalletId = PalletId(*b"py/ascon");
	pub const LiquidityWithdrawalFee: Permill = Permill::from_percent(0);
	pub LpFee: Permill =  Permill::from_rational(3u32, 1_000u32);
	/// The highest swap fee `AdminOrigin` can set on a single pool.
	pub MaxSwapFee: Permill = Permill::from_percent(2);
	// Storage deposit for pool setup within asset conversion pallet
	// and pool's lp token creation within assets pallet.
	pub const PoolSetupFee: Balance = system_para_deposit(1, 4) + AssetDeposit::get();
}

pub type PoolIdToAccountId =
	pallet_asset_conversion::AccountIdConverter<AssetConversionPalletId, (Location, Location)>;

impl pallet_asset_conversion::Config for Runtime {
	type RuntimeEvent = RuntimeEvent;
	type Balance = Balance;
	type HigherPrecisionBalance = sp_core::U256;
	type AssetKind = Location;
	type Assets = NativeAndAssets;
	type PoolId = (Self::AssetKind, Self::AssetKind);
	type PoolLocator = pallet_asset_conversion::WithFirstAsset<
		DotLocation,
		AccountId,
		Self::AssetKind,
		PoolIdToAccountId,
	>;
	type PoolAssetId = u32;
	type PoolAssets = PoolAssets;
	type PoolSetupFee = PoolSetupFee;
	type PoolSetupFeeAsset = DotLocation;
	type PoolSetupFeeTarget = ResolveAssetTo<staking::DapStagingAccount, Self::Assets>;
	type LiquidityWithdrawalFee = LiquidityWithdrawalFee;
	type LPFee = LpFee;
	type AdminOrigin = AssetsForceOrigin;
	type MaxSwapFee = MaxSwapFee;
	type PalletId = AssetConversionPalletId;
	type MaxSwapPathLength = ConstU32<3>;
	type MintMinLiquidity = ConstU128<100>;
	type WeightInfo = weights::pallet_asset_conversion::WeightInfo<Runtime>;
	#[cfg(feature = "runtime-benchmarks")]
	type BenchmarkHelper = assets_common::benchmarks::AssetPairFactory<
		DotLocation,
		parachain_info::Pallet<Runtime>,
		xcm_config::TrustBackedAssetsPalletIndex,
		Self::AssetKind,
	>;
}

parameter_types! {
	pub const PreimageBaseDeposit: Balance = system_para_deposit(2, 64);
	pub const PreimageByteDeposit: Balance = system_para_deposit(0, 1);
	pub const PreimageHoldReason: RuntimeHoldReason =
		RuntimeHoldReason::Preimage(pallet_preimage::HoldReason::Preimage);
}

impl pallet_preimage::Config for Runtime {
	type WeightInfo = weights::pallet_preimage::WeightInfo<Runtime>;
	type RuntimeEvent = RuntimeEvent;
	type Currency = Balances;
	type ManagerOrigin = EnsureRoot<AccountId>;
	type Consideration = HoldConsideration<
		AccountId,
		Balances,
		PreimageHoldReason,
		LinearStoragePrice<PreimageBaseDeposit, PreimageByteDeposit, Balance>,
	>;
}

parameter_types! {
	pub ZeroWeight: Weight = Weight::zero();
	pub const NoPreimagePostponement: Option<u32> = Some(10);
}

/// Used the compare the privilege of an origin inside the scheduler.
pub struct OriginPrivilegeCmp;

impl PrivilegeCmp<OriginCaller> for OriginPrivilegeCmp {
	fn cmp_privilege(left: &OriginCaller, right: &OriginCaller) -> Option<Ordering> {
		if left == right {
			return Some(Ordering::Equal);
		}

		match (left, right) {
			// Root is greater than anything.
			(OriginCaller::system(frame_system::RawOrigin::Root), _) => Some(Ordering::Greater),
			// For every other origin we don't care, as they are not used for `ScheduleOrigin`.
			_ => None,
		}
	}
}

impl pallet_scheduler::Config for Runtime {
	type RuntimeOrigin = RuntimeOrigin;
	type RuntimeEvent = RuntimeEvent;
	type PalletsOrigin = OriginCaller;
	type RuntimeCall = RuntimeCall;
	type MaximumWeight = dynamic_params::scheduler::MaximumWeight;
	// Also allow Treasurer to schedule recurring payments.
	type ScheduleOrigin = EitherOf<EnsureRoot<AccountId>, Treasurer>;
	type MaxScheduledPerBlock = dynamic_params::scheduler::MaxScheduledPerBlock;
	type WeightInfo = weights::pallet_scheduler::WeightInfo<Runtime>;
	type OriginPrivilegeCmp = OriginPrivilegeCmp;
	type Preimages = Preimage;
	type BlockNumberProvider = RelaychainDataProvider<Runtime>;
}

pub struct DynamicParameterOrigin;
impl frame_support::traits::EnsureOriginWithArg<RuntimeOrigin, RuntimeParametersKey>
	for DynamicParameterOrigin
{
	type Success = ();

	fn try_origin(
		origin: RuntimeOrigin,
		key: &RuntimeParametersKey,
	) -> Result<Self::Success, RuntimeOrigin> {
		use crate::RuntimeParametersKey::*;

		match key {
			StakingElection(_) =>
				EitherOf::<EnsureRoot<AccountId>, StakingAdmin>::ensure_origin(origin.clone()),
			// technical params, can be controlled by the fellowship voice.
			Scheduler(_) |
			MessageQueue(_) |
			AliasAccounts(
				dynamic_params::alias_accounts::ParametersKey::StaleAliasSweepInterval(_),
			) => EitherOfDiverse::<EnsureRoot<AccountId>, WhitelistedCaller>::ensure_origin(
				origin.clone(),
			)
			.map(|_success| ()),
			// Economic param, and the switch that opens alias registration. Root only: the
			// whitelisted caller must not be able to open registration on its own.
			AliasAccounts(dynamic_params::alias_accounts::ParametersKey::AliasFee(_)) =>
				<EnsureRoot<AccountId> as EnsureOrigin<RuntimeOrigin>>::ensure_origin(
					origin.clone(),
				)
				.map(|_success| ()),
		}
		.map_err(|_| origin)
	}

	#[cfg(feature = "runtime-benchmarks")]
	fn try_successful_origin(_key: &RuntimeParametersKey) -> Result<RuntimeOrigin, ()> {
		// Provide the origin for the parameter returned by `Default`:
		Ok(RuntimeOrigin::root())
	}
}

impl pallet_parameters::Config for Runtime {
	type RuntimeEvent = RuntimeEvent;
	type RuntimeParameters = RuntimeParameters;
	type AdminOrigin = DynamicParameterOrigin;
	type WeightInfo = weights::pallet_parameters::WeightInfo<Runtime>;
}

/// Dynamic params that can be adjusted at runtime.
#[dynamic_params(RuntimeParameters, pallet_parameters::Parameters::<Runtime>)]
pub mod dynamic_params {
	use super::*;
	/// Parameters used to `election-provider-multi-block` and friends.
	#[dynamic_pallet_params]
	#[codec(index = 0)]
	pub mod staking_election {
		/// Signed phase duration for election-provider-multi-block.
		#[codec(index = 0)]
		pub static SignedPhase: BlockNumber = 30 * MINUTES;
		/// Maximum signed submissions allowed for election-provider-multi-block.
		#[codec(index = 1)]
		pub static MaxSignedSubmissions: u32 = 16;
		/// Unsigned phase duration for election-provider-multi-block.
		#[codec(index = 2)]
		pub static UnsignedPhase: BlockNumber = 15 * MINUTES;
		/// Miner pages for unsigned phase.
		#[codec(index = 3)]
		pub static MinerPages: u32 = 4;
		/// Maximum electing voters.
		#[codec(index = 4)]
		pub static MaxElectingVoters: u32 = 22_500;
		/// Target snapshot per block for validators.
		///
		/// Safety note: This increases the weight of `on_initialize_into_snapshot_msp` weight.
		///
		/// Should always be equal to `staking.maxValidatorsCount`.
		#[codec(index = 5)]
		pub static TargetSnapshotPerBlock: u32 = 2000;

		/// This is the upper bound on how much we are willing to inflate per era. We also emit a
		/// warning event in case an era is longer than this amount.
		///
		/// Under normal conditions, this upper bound is never needed, and eras would be 24h each
		/// exactly. Yet, since this is the first deployment of pallet-staking-async, there might be
		/// misconfiguration, so we allow up to 12h more in each era.
		#[codec(index = 6)]
		pub static MaxEraDuration: u64 = 36 * (1000 * 60 * 60);
	}

	/// Parameters about the scheduler pallet.
	#[dynamic_pallet_params]
	#[codec(index = 1)]
	pub mod scheduler {
		/// Maximum items scheduled per block.
		#[codec(index = 0)]
		pub static MaxScheduledPerBlock: u32 = 50;

		/// Maximum amount of weight given to execution of scheduled tasks on-init in scheduler
		#[codec(index = 1)]
		pub static MaximumWeight: Weight =
			Perbill::from_percent(80) * RuntimeBlockWeights::get().max_block;
	}

	/// Parameters about the MQ pallet.
	#[dynamic_pallet_params]
	#[codec(index = 2)]
	pub mod message_queue {
		/// Max weight used on-init.
		#[codec(index = 0)]
		pub static MaxOnInitWeight: Option<Weight> =
			Some(Perbill::from_percent(50) * RuntimeBlockWeights::get().max_block);

		/// Max weight used on-idle.
		#[codec(index = 1)]
		pub static MaxOnIdleWeight: Option<Weight> =
			Some(Perbill::from_percent(50) * RuntimeBlockWeights::get().max_block);
	}

	/// Parameters about the alias-accounts pallet.
	#[dynamic_pallet_params]
	#[codec(index = 3)]
	pub mod alias_accounts {
		/// PGAS burned on each paid alias registration or account swap.
		/// `None` closes alias registration.
		///
		/// PASEO NOTE: this default of `None` is what preserves current on-chain behaviour.
		/// Before individuality v0.3.1 the fee lived in the pallet's own `AliasAccounts::AliasFee`
		/// storage, settable by `FeeManagerOrigin`. That key has never been set on Paseo Asset
		/// Hub, so `register_alias` has always failed with `AliasFeeUnset` and alias registration
		/// is, in effect, already closed. Binding this to any `Some(_)` value would *open*
		/// registration at the moment of enactment, silently and with no extrinsic. Root can
		/// open it deliberately later via `Parameters::set_parameter`.
		#[codec(index = 0)]
		pub static AliasFee: Option<Balance> = None;

		/// Blocks between the offchain worker's sweeps for stale alias mappings.
		///
		/// One sweep reads every mapping, and a mapping waits out `MappingRetention` before it can
		/// go at all, so hours between sweeps cost nothing in timeliness. Governance raises this if
		/// the scan proves expensive on a chain with many mappings.
		#[codec(index = 1)]
		pub static StaleAliasSweepInterval: BlockNumber = HOURS;
	}

	// PASEO NOTE: `#[codec(index = 4)]` was the `dotns_gateway` group. individuality-community#253
	// moved those limits into the gateway's own `Limits` storage, set by
	// `DotnsGateway::set_limits`. No key of that group was ever set on-chain.
}

#[cfg(feature = "runtime-benchmarks")]
impl Default for RuntimeParameters {
	fn default() -> Self {
		RuntimeParameters::StakingElection(
			dynamic_params::staking_election::Parameters::SignedPhase(
				dynamic_params::staking_election::SignedPhase,
				Some(30 * MINUTES),
			),
		)
	}
}

parameter_types! {
	pub PalletClaimsPrefix: &'static [u8] = b"Pay DOTs to the Polkadot account:";
}

impl pallet_claims::Config for Runtime {
	type RuntimeEvent = RuntimeEvent;
	type VestingSchedule = Vesting;
	type Prefix = PalletClaimsPrefix;
	/// Only Root can move a claim.
	type MoveClaimOrigin = EnsureRoot<AccountId>;
	type WeightInfo = weights::polkadot_runtime_common_claims::WeightInfo<Runtime>;
}

parameter_types! {
	pub PalletAssetsIndex: usize = <crate::Assets as frame_support::pallet_prelude::PalletInfoAccess>::index();
	// Assets of the Stellaswap account that will be migrated.
	pub RelevantAssets: Vec<Location> = vec![
		// USDT
		Location::new(
			0,
			[
				Junction::PalletInstance(PalletAssetsIndex::get() as u8),
				Junction::GeneralIndex(1984),
			],
		),
		// USDC
		Location::new(
			0,
			[
				Junction::PalletInstance(PalletAssetsIndex::get() as u8),
				Junction::GeneralIndex(1337),
			],
		),
		// DED
		Location::new(
			0,
			[
				Junction::PalletInstance(PalletAssetsIndex::get() as u8),
				Junction::GeneralIndex(30),
			],
		),
		// TSN
		Location::new(
			0,
			[
				Junction::PalletInstance(PalletAssetsIndex::get() as u8),
				Junction::GeneralIndex(1107),
			],
		),
	];
}

impl pallet_ah_ops::Config for Runtime {
	type RuntimeEvent = RuntimeEvent;
	type Currency = Balances;
	type Fungibles = NativeAndAssets;
	type AssetId = Location;
	type RelevantAssets = RelevantAssets;
	type RcBlockNumberProvider = RelaychainDataProvider<Runtime>;
	type MigrateOrigin = EnsureRoot<AccountId>;
	type WeightInfo = weights::pallet_ah_ops::WeightInfo<Runtime>;
	type MigrationCompletion = ConstBool<true>;
	type TreasuryPreMigrationAccount = xcm_config::PreMigrationRelayTreasuryPalletAccount;
	type TreasuryPostMigrationAccount = xcm_config::PostMigrationTreasuryAccount;
	type MigrationStartBlock = MigrationStartBlock;
	type MigrationEndBlock = MigrationEndBlock;
}

parameter_types! {
	/// Paseo testnet AHM has not yet executed; sentinel 0 until actual block numbers are known.
	pub MigrationStartBlock: BlockNumberFor<Runtime> = 0u32;
	pub MigrationEndBlock: BlockNumberFor<Runtime> = 0u32;
}

// PSM configuration, copied from Asset Hub Polkadot (polkadot-fellows/runtimes#1252).
// The pallet takes index 59 because 56 is already `AssetsFreezer` in this runtime.
parameter_types! {
	/// Deposit held from the asset owner on `create_psm`.
	pub const PsmCreationDeposit: Balance = 100 * UNITS;
	pub PsmHoldReason: RuntimeHoldReason =
		RuntimeHoldReason::Psm(pallet_psm::HoldReason::CreationDeposit);
	/// Root creates a PSM without a depositor and pays no deposit.
	pub const NoPsmDepositor: Option<AccountId> = None;
	pub const PsmPalletId: PalletId = PalletId(*b"py/pegsm");
}

type PsmAssets = psm::UnionOf<
	Assets,
	ForeignAssets,
	LocalFromLeft<
		AssetIdForTrustBackedAssetsConvert<TrustBackedAssetsPalletLocation, Location>,
		AssetIdForTrustBackedAssets,
		Location,
	>,
	Location,
	AccountId,
>;

type PsmCreateOrigin = EitherOf<
	pallet_psm::EnsureAssetOwner<Runtime>,
	EnsureRootWithSuccess<AccountId, NoPsmDepositor>,
>;

#[cfg(feature = "runtime-benchmarks")]
pub struct PsmBenchmarkHelper;
#[cfg(feature = "runtime-benchmarks")]
impl pallet_psm::BenchmarkHelper<Location, AccountId> for PsmBenchmarkHelper {
	fn get_asset_id(asset_index: u32) -> Location {
		Location::new(0, [PalletInstance(50), GeneralIndex(asset_index.into())])
	}

	fn create_asset(asset_id: Location, owner: &AccountId, decimals: u8) {
		use frame_support::traits::fungibles::{
			metadata::Mutate as MetadataMutate, Create, Inspect,
		};
		if !<PsmAssets as Inspect<AccountId>>::asset_exists(asset_id.clone()) {
			let _ =
				<PsmAssets as Create<AccountId>>::create(asset_id.clone(), owner.clone(), true, 1);
		}
		let _ = Balances::force_set_balance(
			RuntimeOrigin::root(),
			owner.clone().into(),
			10u128.pow(18),
		);
		let _ = <PsmAssets as MetadataMutate<AccountId>>::set(
			asset_id,
			owner,
			b"Benchmark".to_vec(),
			b"BNC".to_vec(),
			decimals,
		);
	}
}

impl pallet_psm::Config for Runtime {
	type Fungibles = PsmAssets;
	type Consideration = HoldConsideration<
		AccountId,
		Balances,
		PsmHoldReason,
		ConstantStoragePrice<PsmCreationDeposit, Balance>,
	>;
	type CreateOrigin = PsmCreateOrigin;
	type RuntimeOrigin = RuntimeOrigin;
	type PalletsOrigin = OriginCaller;
	type AssetId = Location;
	type WeightInfo = weights::pallet_psm::WeightInfo<Runtime>;
	type PalletId = PsmPalletId;
	type MaxExternals = ConstU32<5>;
	#[cfg(feature = "runtime-benchmarks")]
	type BenchmarkHelper = PsmBenchmarkHelper;
}

parameter_types! {
	pub const DepositPerItem: Balance = system_para_deposit(1, 0);
	pub const DepositPerChildTrieItem: Balance = system_para_deposit(1, 0) / 100;
	pub const DepositPerByte: Balance = system_para_deposit(0, 1);
	pub CodeHashLockupDepositPercent: Perbill = Perbill::from_percent(30);
	pub const MaxEthExtrinsicWeight: FixedU128 = FixedU128::from_rational(5, 10);
	/// Fraction of a PGAS-backed storage deposit refunded when the deposit is released.
	/// The rest is burned, so contracts cannot mint free PGAS via storage churn.
	pub const PGasRefundPercent: Perbill = Perbill::from_percent(10);
}

parameter_types! {
	pub const ScarcityDepositBase: Balance = system_para_deposit(1, 0);
	pub const ScarcityDepositPerByte: Balance = system_para_deposit(0, 1);
	pub const ScarcityHoldReason: RuntimeHoldReason =
		RuntimeHoldReason::Scarcity(indiv_pallet_scarcity::HoldReason::StorageDeposit);
}

/// Storage price shared by every Scarcity deposit converter: a per-record base plus a
/// per-byte price over the footprint's logical encoded size.
pub type ScarcityStoragePrice =
	LinearStoragePrice<ScarcityDepositBase, ScarcityDepositPerByte, Balance>;

impl indiv_pallet_scarcity::Config for Runtime {
	type RuntimeEvent = RuntimeEvent;
	type WeightInfo = weights::indiv_pallet_scarcity::WeightInfo<Runtime>;
	type UnixTime = Timestamp;
	type Balance = Balance;
	// The pallet aggregates exact deposit sums per collection; the consideration ticket
	// receives that sum directly, hence the `Identity` conversion over `Balance`.
	type Consideration = HoldConsideration<
		AccountId,
		Balances,
		ScarcityHoldReason,
		sp_runtime::traits::Identity,
		Balance,
	>;
	type CollectionDeposit = ScarcityStoragePrice;
	type ItemDeposit = ScarcityStoragePrice;
	type InstanceDeposit = ScarcityStoragePrice;
	type MetadataDeposit = ScarcityStoragePrice;
	type MaxKeyLen = ConstU32<32>;
	type MaxValueLen = ConstU32<256>;
	type MaxCollectionMetadata = ConstU32<100>;
	type MaxItemMetadata = ConstU32<100>;
	type MaxInstanceMetadata = ConstU32<16>;
	// Matches Coinage's `CoinFailureLockPeriod` and paces retries of a failing purse key.
	type LockPeriod = ConstU64<60>;
	type MaxTransferPriority = ConstU64<1_000_000>;
	// Matches Coinage's `MaximumAge`: the feeless moves one mint buys, after which a move is paid
	// for and the budget refills.
	type MaximumMoves = ConstU16<16>;
	// Clears a collection's nft-claims minter registration when the collection is deleted, so no
	// registration outlives the collection it names.
	type OnCollectionDeleted = indiv_pallet_nft_claims::ClearCollectionMinter<Runtime>;
	// Clears the registration on an ownership handover too, so a round trip back to the
	// registering owner cannot reactivate it.
	type OnCollectionOwnerChanged = indiv_pallet_nft_claims::ClearCollectionMinter<Runtime>;
	// A purse key needs no account, so `AutoMapper` never sees one. Registering it at mint time
	// is what lets the ERC-721 view resolve its address back to the key.
	#[cfg(not(feature = "runtime-benchmarks"))]
	type OnPurseOccupied = indiv_precompile_scarcity::MapPurseKey<Runtime>;
	// Every entry that occupies a key adds `on_purse_occupied_weight()` on its own, so a
	// benchmark that ran the real handler would charge it twice.
	#[cfg(feature = "runtime-benchmarks")]
	type OnPurseOccupied = ();
	// The collections are exposed as ERC-721 contracts, whose `name`, `symbol` and `tokenURI`
	// are `string`. Held here so the rule covers the extrinsics too, not only the precompile.
	type MetadataPolicy = indiv_precompile_scarcity::Erc721MetadataPolicy<Runtime>;
	// A deployed contract holds any number of instances, so a game can keep several players'
	// stakes. Every other key receives one while it holds none, and an address whose code is
	// gone keeps what it held.
	type ContractAccounts = indiv_precompile_scarcity::ReviveContracts<Runtime>;
}

impl pallet_revive::Config for Runtime {
	type Time = Timestamp;
	// Zero until every eth-rpc that serves the chain reads receipt data V2.
	type MaxOutsideFrameLogs = ConstU32<0>;
	type Balance = Balance;
	type Currency = Balances;
	type RuntimeEvent = RuntimeEvent;
	type RuntimeCall = RuntimeCall;
	type RuntimeOrigin = RuntimeOrigin;
	type DepositPerItem = DepositPerItem;
	type DepositPerChildTrieItem = DepositPerChildTrieItem;
	type DepositPerByte = DepositPerByte;
	// TODO(#840): use `weights::pallet_revive::WeightInfo` here
	type WeightInfo = weights::pallet_revive::WeightInfo<Runtime>;
	type Precompiles = (
		ERC20<Self, InlineIdConfig<{ TRUST_BACKED_ASSETS_PRECOMPILE }>, TrustBackedAssetsInstance>,
		ERC20<Self, InlineIdConfig<{ POOL_ASSETS_PRECOMPILE }>, PoolAssetsInstance>,
		ERC20<
			Self,
			ForeignIdConfig<{ FOREIGN_ASSETS_PRECOMPILE }, Self, ForeignAssetsInstance>,
			ForeignAssetsInstance,
		>,
		XcmPrecompile<Self>,
		AssetConversionPrecompile<{ ASSET_CONVERSION_PRECOMPILE }, Self>,
		VestingPrecompile<Self>,
		PersonhoodCheck<Self>,
		ScarcityCollection<Self, 0x0520>,
		ScarcityFactory<Self, 0x0521>,
		NftClaimsMinter<Self, 0x0522>,
	);
	type AddressMapper = pallet_revive::AccountId32Mapper<Self>;
	type RuntimeMemory = ConstU32<{ 128 * 1024 * 1024 }>;
	type PVFMemory = ConstU32<{ 512 * 1024 * 1024 }>;
	type UploadOrigin = EnsureSigned<Self::AccountId>;
	type InstantiateOrigin = EnsureSigned<Self::AccountId>;
	type RuntimeHoldReason = RuntimeHoldReason;
	type CodeHashLockupDepositPercent = CodeHashLockupDepositPercent;
	type ChainId = ConstU64<420_420_417>;
	type NativeToEthRatio = ConstU32<100_000_000>; // 10^(18 - 10) Eth is 10^18, Native is 10^10.
	type FindAuthor = <Runtime as pallet_authorship::Config>::FindAuthor;
	type AllowEVMBytecode = ConstBool<true>;
	type FeeInfo = pallet_revive::evm::fees::Info<Address, Signature, EthExtraImpl>;
	type MaxEthExtrinsicWeight = MaxEthExtrinsicWeight;
	// Must be set to `false` in a live chain
	type DebugEnabled = ConstBool<false>;
	type AutoMap = ConstBool<true>;
	type GasScale = ConstU32<100_000>;
	type OnBurn = Dap;
	type Deposit = pallet_revive::PGasDeposit<
		Runtime,
		Assets,
		AssetsHolder,
		AssetsFreezer,
		PgasAssetId,
		PGasRefundPercent,
	>;
}

impl pallet_assets_precompiles::ForeignAssetsConfig for Runtime {
	// must match the AssetId type used by the `ForeignAssets` instance
	type ForeignAssetId = <Runtime as pallet_assets::Config<ForeignAssetsInstance>>::AssetId;
	#[cfg(feature = "runtime-benchmarks")]
	type AssetsInstance = ForeignAssetsInstance;
}

impl pallet_assets_precompiles::PermitConfig for Runtime {
	type ChainId = <Runtime as pallet_revive::Config>::ChainId;
	type WeightInfo = weights::pallet_assets_precompiles::WeightInfo<Runtime>;
}

impl pallet_vesting_precompiles::pallet::Config for Runtime {
	type WeightInfo = weights::pallet_vesting_precompiles::WeightInfo<Runtime>;
}

impl cumulus_pallet_weight_reclaim::Config for Runtime {
	type WeightInfo = weights::cumulus_pallet_weight_reclaim::WeightInfo<Runtime>;
}

/// Bridges `pallet-dotns-gateway`'s `AddressMapper` trait to `pallet_revive::AccountId32Mapper`.
pub struct ReviveAddressMapper;
impl indiv_pallet_dotns_gateway::AddressMapper<AccountId> for ReviveAddressMapper {
	fn to_address(account_id: &AccountId) -> sp_core::H160 {
		<pallet_revive::AccountId32Mapper<Runtime> as pallet_revive::AddressMapper<Runtime>>::to_address(account_id)
	}
}

/// Adapter exposing `pallet_revive::Pallet::bare_call` to `pallet-dotns-gateway`.
pub struct ReviveContractCaller;
impl indiv_pallet_dotns_gateway::ContractCaller for ReviveContractCaller {
	fn call(
		dest: sp_core::H160,
		data: Vec<u8>,
		value: u128,
		weight_limit: Weight,
	) -> Result<(Vec<u8>, Weight), indiv_pallet_dotns_gateway::ContractCallError> {
		use pallet_revive::{ExecConfig, TransactionLimits};
		let cr = pallet_revive::Pallet::<Runtime>::bare_call(
			RuntimeOrigin::root(),
			dest,
			value.into(),
			TransactionLimits::WeightAndDeposit {
				weight_limit,
				// Root origin does not pay the deposit cost; per-call storage growth
				// is bounded by `weight_limit.proof_size`.
				deposit_limit: u128::MAX,
			},
			data,
			&ExecConfig::new_substrate_tx(),
		);
		match cr.result {
			Ok(ret) if !ret.did_revert() => Ok((ret.data, cr.weight_consumed)),
			Ok(ret) => Err(indiv_pallet_dotns_gateway::ContractCallError {
				dispatch: sp_runtime::DispatchError::Other("contract reverted"),
				revert_data: Some(ret.data),
				weight_consumed: cr.weight_consumed,
			}),
			Err(e) => Err(indiv_pallet_dotns_gateway::ContractCallError {
				dispatch: e,
				revert_data: None,
				weight_consumed: cr.weight_consumed,
			}),
		}
	}
}

impl indiv_pallet_dotns_gateway::SignedContractCaller<AccountId> for ReviveContractCaller {
	fn call_as(
		account: &AccountId,
		dest: sp_core::H160,
		data: Vec<u8>,
		weight_limit: Weight,
		deposit_limit: u128,
	) -> Result<(Vec<u8>, Weight), indiv_pallet_dotns_gateway::ContractCallError> {
		use pallet_revive::{ExecConfig, TransactionLimits};
		let cr = pallet_revive::Pallet::<Runtime>::bare_call(
			RuntimeOrigin::signed(account.clone()),
			dest,
			0u32.into(),
			TransactionLimits::WeightAndDeposit { weight_limit, deposit_limit },
			data,
			&ExecConfig::new_substrate_tx(),
		);
		match cr.result {
			Ok(ret) if !ret.did_revert() => Ok((ret.data, cr.weight_consumed)),
			Ok(ret) => Err(indiv_pallet_dotns_gateway::ContractCallError {
				dispatch: sp_runtime::DispatchError::Other("contract reverted"),
				revert_data: Some(ret.data),
				weight_consumed: cr.weight_consumed,
			}),
			Err(e) => Err(indiv_pallet_dotns_gateway::ContractCallError {
				dispatch: e,
				revert_data: None,
				weight_consumed: cr.weight_consumed,
			}),
		}
	}
}

parameter_types! {
	// Governance moves the dotNS gateway limits between the minimum and the maximum with
	// `DotnsGateway::set_limits`. The pallet's module doc says what each bound protects.
	//
	// PASEO NOTE: the default contract call proof size is 3 MiB, not upstream's 2 MiB: a dotNS
	// v0.8.0 lite reservation with a base-label reservation measures ~2.26 MB of proof and fails
	// with `DotnsGateway::ContractCallFailed` under 2 MiB.
	pub const DotnsDefaultLimits: indiv_pallet_dotns_gateway::GatewayLimits =
		indiv_pallet_dotns_gateway::GatewayLimits {
			contract_call_weight: Weight::from_parts(100_000_000_000, 3 * 1024 * 1024),
			signature_validity_seconds: 24 * 60 * 60,
			future_skew_seconds: 30,
		};
	pub const DotnsMinLimits: indiv_pallet_dotns_gateway::GatewayLimits =
		indiv_pallet_dotns_gateway::GatewayLimits {
			contract_call_weight: Weight::from_parts(32_000_000_000, 2 * 1024 * 1024),
			signature_validity_seconds: 60,
			future_skew_seconds: 0,
		};
	pub const DotnsMaxLimits: indiv_pallet_dotns_gateway::GatewayLimits =
		indiv_pallet_dotns_gateway::GatewayLimits {
			contract_call_weight: Weight::from_parts(128_000_000_000, 4 * 1024 * 1024),
			signature_validity_seconds: 24 * 60 * 60,
			future_skew_seconds: 5 * 60,
		};
	pub const DotnsGatewayPalletId: PalletId = PalletId(*b"py/dotns");
}

parameter_types! {
	/// The suffix spliced into every product context on this chain.
	///
	/// Bound to the shared `system-parachains-constants` value, NOT to a literal: Asset Hub and
	/// People must derive identical product contexts or the same human derives a different alias
	/// on each chain and the personhood namespace splits. Stating it once is what makes the two
	/// runtimes provably agree. Upstream's default is `b"paseo"`; Paseo uses `b"dot"`.
	pub DefaultNetworkSuffix: indiv_support::context::ProductContextNetworkSuffix =
		system_parachains_constants::paseo::individuality::NETWORK_SUFFIX
			.to_vec()
			.try_into()
			.expect("NETWORK_SUFFIX fits MAX_NETWORK_SUFFIX_LENGTH; qed");
}

impl indiv_pallet_network_suffix::Config for Runtime {
	type UpdateOrigin = EnsureRoot<Self::AccountId>;
	type DefaultSuffix = DefaultNetworkSuffix;
	type WeightInfo = weights::indiv_pallet_network_suffix::WeightInfo<Runtime>;
}

impl indiv_pallet_dotns_gateway::Config for Runtime {
	type WeightInfo = weights::indiv_pallet_dotns_gateway::WeightInfo<Runtime>;
	type Suffix = NetworkSuffix;
	type MemberService = MembersSubscriber;
	type ContractCaller = ReviveContractCaller;
	type AddressMapper = ReviveAddressMapper;
	type DefaultLimits = DotnsDefaultLimits;
	type MinLimits = DotnsMinLimits;
	type MaxLimits = DotnsMaxLimits;
	type UnixTime = Timestamp;
	type AttestationAllowanceManager = EnsureRoot<AccountId>;
	type DispatcherAddressManager = EnsureRoot<AccountId>;
	type PalletId = DotnsGatewayPalletId;
	type MaintenanceOrigin = EnsureRoot<AccountId>;
	type MaintainerCallsManager = EnsureRoot<AccountId>;
	type AttestationSignature = Signature;
	#[cfg(feature = "runtime-benchmarks")]
	type BenchmarkHelper = DotnsGatewayBenchHelper;
}

#[cfg(feature = "runtime-benchmarks")]
pub struct DotnsGatewayBenchHelper;

#[cfg(feature = "runtime-benchmarks")]
impl indiv_pallet_dotns_gateway::benchmarking::BenchmarkHelper<Runtime>
	for DotnsGatewayBenchHelper
{
	fn setup_ring_root(
		identifier: &indiv_support::traits::Identifier,
		ring_index: indiv_support::traits::RingIndex,
	) -> indiv_support::traits::RevisionIndex {
		use frame_support::traits::UnixTime;

		let ring_exponent = if identifier == indiv_support::traits::PEOPLE_LITE_IDENTIFIER {
			<Runtime as indiv_pallet_alias_accounts::Config>::PeopleLiteRingExponent::get()
		} else {
			<Runtime as indiv_pallet_alias_accounts::Config>::PeopleRingExponent::get()
		};
		let real_root = bandersnatch_bench::seed_ring_root(ring_exponent);

		// Filling the sliding window to capacity for worst-case verify_membership iteration
		let now = <Timestamp as UnixTime>::now().as_secs();
		let max_recent = <<Runtime as indiv_pallet_members_subscriber::Config>::MaxRecentRootsPerRing
			as frame_support::traits::Get<u32>>::get();
		let mut roots: frame_support::BoundedVec<_, _> = frame_support::BoundedVec::new();
		for i in 0..max_recent {
			roots
				.try_push(indiv_pallet_members_subscriber::types::RingCommitmentRecord::<Runtime> {
					root: <Runtime as indiv_pallet_members_subscriber::benchmarking::BenchmarkHelper<Runtime>>::mock_ring_root(i),
					revision: i + 1,
					source_time: now,
					source_sequence: 0,
				})
				.expect("within MaxRecentRootsPerRing bound");
		}
		let last_idx = roots.len() - 1;
		roots[last_idx].root = real_root;
		// `RingRoots` gained a leading `Generation` key in v0.3.1; write through the pallet
		// helper so the bench seeds the CURRENT generation prefix rather than a stale one.
		indiv_pallet_members_subscriber::Pallet::<Runtime>::set_current_ring_roots(
			identifier, ring_index, roots,
		);
		indiv_pallet_members_subscriber::RingCollectionExponents::<Runtime>::insert(
			*identifier,
			ring_exponent,
		);
		max_recent
	}

	fn valid_proof(
		collection: &indiv_pallet_dotns_gateway::Collection,
		message: &[u8],
	) -> indiv_pallet_dotns_gateway::ProofOf<Runtime> {
		let ring_exponent = if collection == &indiv_pallet_dotns_gateway::Collection::PeopleLite {
			<Runtime as indiv_pallet_alias_accounts::Config>::PeopleLiteRingExponent::get()
		} else {
			<Runtime as indiv_pallet_alias_accounts::Config>::PeopleRingExponent::get()
		};
		bandersnatch_bench::create_proof(ring_exponent, message)
	}

	fn candidate() -> AccountId {
		bandersnatch_bench::bench_candidate()
	}

	fn sign(message: &[u8]) -> Signature {
		bandersnatch_bench::bench_sign(message)
	}

	fn set_time(seconds: u64) {
		pallet_timestamp::Now::<Runtime>::put(seconds.saturating_mul(1_000));
	}
}

/// Bandersnatch + sr25519 helpers shared by the dotNS gateway benchmark.
#[cfg(feature = "runtime-benchmarks")]
mod bandersnatch_bench {
	use super::{AccountId, Signature};
	use indiv_support::{genesis::ring_verifier_builder_params, traits::RingExponent};
	use sp_core::{crypto::KeyTypeId, sr25519};
	use sp_runtime::{traits::IdentifyAccount, MultiSignature, MultiSigner};
	use verifiable::{
		ring::{
			ark_vrf::suites::bandersnatch::BandersnatchSha512Ell2,
			bandersnatch::BandersnatchVrfVerifiable, RingDomainSize,
		},
		GenerateVerifiable,
	};

	type Crypto = BandersnatchVrfVerifiable;

	const BENCH_RING_SECRET: [u8; 32] = [42u8; 32];
	const DOTNS_BENCH_KEY_TYPE: KeyTypeId = KeyTypeId(*b"dnbe");
	const DOTNS_BENCH_SEED: &[u8] = b"//DotnsGatewayBench";

	fn ensure_bench_key() -> sr25519::Public {
		let existing = sp_io::crypto::sr25519_public_keys(DOTNS_BENCH_KEY_TYPE);
		if let Some(pk) = existing.first() {
			return *pk;
		}
		sp_io::crypto::sr25519_generate(DOTNS_BENCH_KEY_TYPE, Some(DOTNS_BENCH_SEED.to_vec()))
	}

	pub fn bench_candidate() -> AccountId {
		MultiSigner::Sr25519(ensure_bench_key()).into_account()
	}

	pub fn bench_sign(message: &[u8]) -> Signature {
		let pk = ensure_bench_key();
		let sig = sp_io::crypto::sr25519_sign(DOTNS_BENCH_KEY_TYPE, &pk, message)
			.expect("bench key was just inserted");
		MultiSignature::Sr25519(sig)
	}

	fn ring_setup(
		ring_exponent: RingExponent,
	) -> (
		<Crypto as GenerateVerifiable>::Members,
		<Crypto as GenerateVerifiable>::Member,
		<Crypto as GenerateVerifiable>::Secret,
		<Crypto as GenerateVerifiable>::Config,
	) {
		let domain: RingDomainSize =
			ring_exponent.try_into().expect("RingExponent maps to RingDomainSize");
		let chunks = ring_verifier_builder_params::<BandersnatchSha512Ell2>(domain);

		let secret = Crypto::new_secret(BENCH_RING_SECRET);
		let member = Crypto::member_from_secret(&secret);

		let mut intermediate = Crypto::start_members(domain);
		Crypto::push_members(&mut intermediate, core::iter::once(member), |range| {
			Ok(chunks[range].to_vec())
		})
		.expect("push_members for single bench member");
		let members = Crypto::finish_members(intermediate);
		(members, member, secret, domain)
	}

	pub fn seed_ring_root(ring_exponent: RingExponent) -> <Crypto as GenerateVerifiable>::Members {
		ring_setup(ring_exponent).0
	}

	pub fn create_proof(
		ring_exponent: RingExponent,
		message: &[u8],
	) -> <Crypto as GenerateVerifiable>::Proof {
		let (_members, member, secret, capacity) = ring_setup(ring_exponent);
		let commitment = Crypto::open(capacity, &member, core::iter::once(member)).expect("open");
		let (proof, _alias) = Crypto::create(
			commitment,
			&secret,
			&indiv_pallet_dotns_gateway::Pallet::<crate::Runtime>::proof_context()[..],
			message,
		)
		.expect("create proof");
		proof
	}
}

/// A really small allowance: any non-trivial extrinsic fee exhausts it, so
/// every `register_name` attempt relies on [`OperationAllowedOneTimeExcess`]
/// to be admitted, then locks the alias out until recovery brings the usage
/// back to zero.
const DOTNS_PERSON_REGISTRATION_ALLOWANCE_MAX: Balance = MILLICENTS;
/// Recover enough so that if a call to the name registration fails, another one can be retried in
/// about 30 minutes. The 50 CENTS number is based on napkin math I did looking at the weight of the
/// call.
const DOTNS_PERSON_REGISTRATION_ALLOWANCE_RECOVERY: Balance =
	50 * CENTS / ((30 * MINUTES) as Balance);

#[derive(
	Clone,
	Encode,
	Decode,
	Debug,
	MaxEncodedLen,
	scale_info::TypeInfo,
	Eq,
	PartialEq,
	DecodeWithMemTracking,
)]
pub enum RestrictedEntity {
	/// A full-person dotNS registration attempt, keyed by the anonymous alias
	/// derived from the ring proof in [`indiv_pallet_dotns_gateway::AsDotnsGateway`].
	DotnsPersonRegistration(indiv_support::traits::Alias),
}

impl indiv_pallet_origin_restriction::RestrictedEntity<OriginCaller, Balance> for RestrictedEntity {
	fn allowance(&self) -> indiv_pallet_origin_restriction::Allowance<Balance> {
		match self {
			RestrictedEntity::DotnsPersonRegistration(_) =>
				indiv_pallet_origin_restriction::Allowance {
					max: DOTNS_PERSON_REGISTRATION_ALLOWANCE_MAX,
					recovery_per_block: DOTNS_PERSON_REGISTRATION_ALLOWANCE_RECOVERY,
				},
		}
	}

	fn restricted_entity(origin_caller: &OriginCaller) -> Option<Self> {
		match origin_caller {
			OriginCaller::DotnsGateway(indiv_pallet_dotns_gateway::Origin::PersonRegistration(
				alias,
			)) => Some(RestrictedEntity::DotnsPersonRegistration(*alias)),
			_ => None,
		}
	}
}

pub struct OperationAllowedOneTimeExcess;
impl ContainsPair<RestrictedEntity, RuntimeCall> for OperationAllowedOneTimeExcess {
	fn contains(entity: &RestrictedEntity, call: &RuntimeCall) -> bool {
		match entity {
			RestrictedEntity::DotnsPersonRegistration(_) => matches!(
				call,
				RuntimeCall::DotnsGateway(indiv_pallet_dotns_gateway::Call::register_name { .. })
			),
		}
	}
}

#[cfg(feature = "runtime-benchmarks")]
pub struct OriginRestrictionBenchmarkHelper;
#[cfg(feature = "runtime-benchmarks")]
impl indiv_pallet_origin_restriction::BenchmarkHelper<OriginCaller, RuntimeCall>
	for OriginRestrictionBenchmarkHelper
{
	fn excess_pair() -> (OriginCaller, RuntimeCall) {
		(
			OriginCaller::DotnsGateway(indiv_pallet_dotns_gateway::Origin::PersonRegistration(
				[0u8; 32],
			)),
			RuntimeCall::DotnsGateway(indiv_pallet_dotns_gateway::Call::register_name {
				who: AccountId::from([0u8; 32]),
				label: indiv_pallet_dotns_gateway::BaseLabel::try_from(b"a".to_vec())
					.expect("single byte label fits"),
				link: indiv_pallet_dotns_gateway::Link::None(
					indiv_pallet_dotns_gateway::ChatKey::from([0u8; 65]),
				),
			}),
		)
	}
}

impl indiv_pallet_origin_restriction::Config for Runtime {
	type WeightInfo = weights::indiv_pallet_origin_restriction::WeightInfo<Runtime>;
	// individuality v0.3.1 added this associated type; the pallet requires a parachain to use the
	// relay block number so the allowance recovery rate is independent of local block production.
	// Matches upstream `next-asset-hub-paseo`.
	type BlockNumberProvider = RelaychainDataProvider<Runtime>;
	type RestrictedEntity = RestrictedEntity;
	type OperationAllowedOneTimeExcess = OperationAllowedOneTimeExcess;
	#[cfg(feature = "runtime-benchmarks")]
	type BenchmarkHelper = OriginRestrictionBenchmarkHelper;
}

/// Resolves the origin of an NFT claim to the identity the credit's leaf binds.
///
/// The origin stays signed in both cases, since no transaction extension promotes it to an alias
/// origin. Under [`ClaimantKind::Person`] the alias comes from the signer's `AccountToAlias`
/// binding, in whichever collection and context it was registered. An alias from another context
/// is a different value, so it rehashes to a leaf that no tree holds.
///
/// The claim does not apply the alias-accounts grace policy to the binding's ring revision, unlike
/// a `personhood_info` lookup. The game chain awards the credit to the alias before the claim, so a
/// revision that goes stale after the award still resolves to its person. A stale binding stays
/// claimable until someone calls `clean_up_stale_alias`, which deletes the `AccountToAlias` entry.
/// The claim then fails until the person binds the alias again with a proof against a live
/// revision.
pub struct EnsureCreditClaimant;
impl
	frame_support::traits::EnsureOriginWithArg<RuntimeOrigin, indiv_pallet_nft_claims::ClaimantKind>
	for EnsureCreditClaimant
{
	type Success = indiv_support::identity::AccountOrPerson<AccountId>;

	fn try_origin(
		o: RuntimeOrigin,
		kind: &indiv_pallet_nft_claims::ClaimantKind,
	) -> Result<Self::Success, RuntimeOrigin> {
		let Ok(frame_system::RawOrigin::Signed(who)) = o.clone().into() else {
			return Err(o);
		};

		// Neither kind replaces the signed origin, so `ChargePGAS` bills the claimant.
		match kind {
			indiv_pallet_nft_claims::ClaimantKind::Account =>
				Ok(indiv_support::identity::AccountOrPerson::Account(who)),

			// The direct read skips the grace policy, so a stale binding resolves.
			indiv_pallet_nft_claims::ClaimantKind::Person =>
				match indiv_pallet_alias_accounts::AccountToAlias::<Runtime>::get(&who) {
					Some(info) =>
						Ok(indiv_support::identity::AccountOrPerson::Person(info.ca.alias)),
					None => Err(o),
				},
		}
	}

	#[cfg(feature = "runtime-benchmarks")]
	fn try_successful_origin(
		kind: &indiv_pallet_nft_claims::ClaimantKind,
	) -> Result<RuntimeOrigin, ()> {
		let who = AccountId::new([1u8; 32]);
		if matches!(kind, indiv_pallet_nft_claims::ClaimantKind::Person) {
			indiv_pallet_alias_accounts::AccountToAlias::<Runtime>::insert(
				&who,
				indiv_pallet_alias_accounts::AliasAccountInfo {
					collection: *indiv_pallet_alias_accounts::PEOPLE_IDENTIFIER,
					revision: 0,
					ring: 0,
					ca: indiv_support::traits::ContextualAlias {
						context: [0u8; 32],
						alias: [1u8; 32],
					},
				},
			);
		}

		Ok(frame_system::RawOrigin::Signed(who).into())
	}
}

parameter_types! {
	/// Metered ceiling for one collection minter contract call. A claim into a
	/// contract-registered collection reserves this plus revive's dispatch base, refunded to what
	/// the call really consumed. Any other claim reserves nothing.
	///
	/// The ceiling is the only bound on a minter call. It covers loading the minter's code and
	/// any code the minter delegates to, at about one byte of proof per byte of code. A minter
	/// that exceeds it fails every claim: the credit stays unspent, and the claimant pays for the
	/// weight consumed.
	///
	/// Deliberately far below the DotNS contract budget: a minter only picks an item index. The
	/// nft-claims `integrity_test` holds the claim worst case plus this ceiling to the block
	/// budget.
	pub const NftClaimsSelectorWeightLimit: Weight =
		Weight::from_parts(5_000_000_000, 512 * 1024);
	/// Maximum storage deposit a collection owner may pay for one minter call.
	///
	/// One PGAS is enough for modest per-claim accounting while bounding the owner's exposure to
	/// a contract they registered.
	pub const NftClaimsSelectorDepositLimit: Balance = UNITS;
}

/// Executes a collection's registered minter contract for `pallet-nft-claims`.
///
/// The contract is called as the current collection owner, who pays its storage deposit up to
/// [`NftClaimsSelectorDepositLimit`]. `PGasDeposit` takes that deposit in PGAS where the owner
/// holds it and in the native token otherwise, so a claim fails once the owner can pay neither.
/// The return must be one canonical ABI `uint32` naming the item to mint.
pub struct NftClaimsCollectionSelector;
impl NftClaimsCollectionSelector {
	/// Calls a minter contract as `owner` under the selector's weight and deposit ceilings.
	/// ABI construction and return validation remain the responsibility of the selector.
	pub fn call(
		owner: AccountId,
		contract: sp_core::H160,
		data: Vec<u8>,
	) -> pallet_revive::ContractResult<pallet_revive::ExecReturnValue, Balance> {
		use pallet_revive::{ExecConfig, TransactionLimits};

		pallet_revive::Pallet::<Runtime>::bare_call(
			RuntimeOrigin::signed(owner),
			contract,
			0u128.into(),
			TransactionLimits::WeightAndDeposit {
				weight_limit: NftClaimsSelectorWeightLimit::get(),
				deposit_limit: NftClaimsSelectorDepositLimit::get(),
			},
			data,
			&ExecConfig::new_substrate_tx(),
		)
	}
}

impl indiv_pallet_nft_claims::CollectionSelector<AccountId> for NftClaimsCollectionSelector {
	fn max_weight(collection: indiv_pallet_scarcity::CollectionId) -> Weight {
		// Only a contract-registered collection reserves the minter ceiling. The claim's weight
		// function makes this read, where it is not charged.
		match indiv_pallet_nft_claims::CollectionMinters::<Runtime>::get(collection) {
			Some(minter)
				if matches!(
					minter.selection,
					indiv_pallet_nft_claims::ItemSelection::Contract(_)
				) =>
				Self::contract_max_weight(),
			_ => Weight::zero(),
		}
	}

	fn contract_max_weight() -> Weight {
		NftClaimsSelectorWeightLimit::get().saturating_add(revive_call_overhead())
	}

	fn validate(contract: sp_core::H160) -> sp_runtime::DispatchResult {
		frame_support::ensure!(
			pallet_revive::AccountInfo::<Runtime>::load_contract(&contract).is_some(),
			indiv_pallet_nft_claims::Error::<Runtime>::MinterNotAContract
		);
		Ok(())
	}

	fn select(
		owner: AccountId,
		contract: sp_core::H160,
		collection: indiv_pallet_scarcity::CollectionId,
		credit: indiv_support::credit_trees::NftClaimCredit,
	) -> Result<indiv_pallet_nft_claims::Selection, indiv_pallet_nft_claims::SelectionError> {
		let cr = Self::call(owner, contract, minter_call_data(collection, credit));
		// A trap, a revert and a malformed return all consumed metered weight, which the claim
		// charges: refunding it would let a gas-burning contract occupy block space for free.
		// Every path adds the dispatch base, which `bare_call` spends outside
		// `weight_consumed`.
		let weight_consumed = cr.weight_consumed.saturating_add(revive_call_overhead());
		let fail = |error: sp_runtime::DispatchError| indiv_pallet_nft_claims::SelectionError {
			error,
			weight_consumed,
		};
		let ret = cr.result.map_err(fail)?;
		if ret.did_revert() {
			log::debug!(
				target: "runtime::nft-claims",
				"minter contract {contract:?} reverted with 0x{}",
				sp_core::hexdisplay::HexDisplay::from(&ret.data)
			);
			return Err(fail(
				indiv_pallet_nft_claims::Error::<Runtime>::MinterContractReverted.into(),
			));
		}
		let item = decode_minter_item(&ret.data).ok_or_else(|| {
			log::debug!(
				target: "runtime::nft-claims",
				"minter contract {contract:?} returned no canonical uint32 item: 0x{}",
				sp_core::hexdisplay::HexDisplay::from(&ret.data)
			);
			fail(indiv_pallet_nft_claims::Error::<Runtime>::MinterContractInvalidReturn.into())
		})?;
		Ok(indiv_pallet_nft_claims::Selection { item, weight_consumed })
	}
}

/// Weight of revive's dispatch base for one contract call, spent on top of the metered weight
/// `bare_call` reports.
fn revive_call_overhead() -> Weight {
	<<Runtime as pallet_revive::Config>::WeightInfo as pallet_revive::WeightInfo>::call()
}

/// ABI-encode `mint(uint32 collection, bytes32 credit)`.
fn minter_call_data(
	collection: indiv_pallet_scarcity::CollectionId,
	credit: indiv_support::credit_trees::NftClaimCredit,
) -> Vec<u8> {
	let mut data = Vec::with_capacity(68);
	data.extend_from_slice(&sp_io::hashing::keccak_256(b"mint(uint32,bytes32)")[..4]);
	data.extend_from_slice(&[0u8; 28]);
	data.extend_from_slice(&collection.to_be_bytes());
	data.extend_from_slice(&credit);
	data
}

/// ABI-decode one canonical `uint32` word, which is the only return a minter may give.
fn decode_minter_item(data: &[u8]) -> Option<indiv_pallet_scarcity::ItemIndex> {
	if data.len() != 32 || data[..28] != [0u8; 28] {
		return None;
	}
	Some(u32::from_be_bytes(data[28..].try_into().ok()?))
}

impl indiv_pallet_nft_claims::Config for Runtime {
	type WeightInfo = weights::indiv_pallet_nft_claims::WeightInfo<Runtime>;
	// The game pallet, which sends the credit trees, runs on the People chain.
	type EnsureGameChainOrigin = EnsureNotifierSibling;
	// At least the game pallet's `MaxCreditTreesPerMessage`, otherwise the batches it sends fail
	// to decode here and their trees never arrive.
	type MaxTreesPerMessage = ConstU32<32>;
	type EnsureClaimant = EnsureCreditClaimant;
	type Nfts = Scarcity;
	type CollectionSelector = NftClaimsCollectionSelector;
	// The game chain awards at most `MaxCreditsPerBlock` credits per block, 1200 on
	// next-people-paseo, so a proof carries at most 11 sibling hashes. 16 covers 65536 leaves,
	// leaving room for that bound to grow without stranding the tail of a tree.
	type MaxProofNodes = ConstU32<16>;
	// The game pallet's `AWARDS_PER_TREE`, which is the most leaves one tree carries.
	// `ClaimedLeaves` holds one bit per leaf, so a tree costs 256 bytes there, and a tree over this
	// bound is refused rather than stored with leaves this chain cannot spend.
	type MaxCreditsPerTree = ConstU32<2048>;
	type UnixTime = Timestamp;
	type TreeTtl = CreditTreeTtl;
	// Above `MaxTreeDeletionsPerMessage`, so one sweep drops no deletion of its own, and with room
	// for the trees fully claimed in the meantime. A deletion is four bytes, so the whole
	// queue costs under a kilobyte of the proof budget.
	type MaxQueuedTreeDeletions = ConstU32<128>;
	// At or below the game pallet's `MaxTreeDeletionsPerMessage`. A larger message fails to decode
	// there, and that chain's own TTL then removes the roots its deletions named.
	//
	// One sweep removes this many trees as well, once a block. One People-chain block awards at
	// most one tree, so a day holds 43200 of them at 2 seconds a block, which 64 a block clears in
	// about an hour of Asset Hub blocks. The rest of each block stays free for ordinary traffic.
	type MaxTreeDeletionsPerMessage = ConstU32<64>;
	type XcmRouter = crate::xcm_config::XcmRouter;
	// The chain `EnsureGameChainOrigin` authenticates, and where the roots come from.
	type GameChainLocation = crate::xcm_config::PeopleLocation;
	// Matches the `NftCredits` index in people-paseo's `construct_runtime!`.
	type GameChainPalletIndex = ConstU8<57>;
	#[cfg(feature = "runtime-benchmarks")]
	type BenchmarkHelper = NftClaimsBenchmarkHelper;
}

parameter_types! {
	/// How long a credit stays claimable, counted from the People-chain block that awarded it.
	///
	/// This is the claim deadline. The sweep removes a tree past it, and nothing can mint that tree's
	/// unclaimed credits again. Three months covers a player who mints a season's worth of games at
	/// once, and keeps Asset Hub from holding a tree per non-empty block for the chain's lifetime.
	///
	/// people-paseo keeps a copy of this constant and derives the TTL for its own roots from it,
	/// so a root outlives the tree built from it.
	pub const CreditTreeTtl: u64 = 90 * 24 * 60 * 60;
}

/// What the claims benchmarks cannot set up themselves: the collection and item a claim mints
/// into, the minter contract, the clock, and the HRMP channel a deletion message goes out over.
/// On a live chain a collection owner and the relay chain's configuration provide these.
#[cfg(feature = "runtime-benchmarks")]
pub struct NftClaimsBenchmarkHelper;
#[cfg(feature = "runtime-benchmarks")]
impl indiv_pallet_nft_claims::BenchmarkHelper<AccountId> for NftClaimsBenchmarkHelper {
	fn prepare_collection(
		owner: &AccountId,
		collection: indiv_pallet_scarcity::CollectionId,
		item: indiv_pallet_scarcity::ItemIndex,
	) {
		use frame_support::traits::fungible::Mutate;

		let owner = owner.clone();
		let _ = Balances::set_balance(&owner, ExistentialDeposit::get().saturating_mul(1_000_000));

		while indiv_pallet_scarcity::NextCollectionId::<Runtime>::get() <= collection {
			Scarcity::do_create_collection(owner.clone()).expect("collection is created; qed");
		}
		while indiv_pallet_scarcity::Collections::<Runtime>::get(collection)
			.expect("the collection was just created; qed")
			.next_item_index <=
			item
		{
			Scarcity::do_define_item(
				owner.clone(),
				collection,
				indiv_pallet_scarcity::Transferability::Transferable,
				alloc::vec::Vec::new(),
			)
			.expect("item is defined; qed");
		}
	}

	fn prepare_contract(owner: &AccountId) -> sp_core::H160 {
		use pallet_revive::call_builder::{Contract, VmBinaryModule};

		Contract::<Runtime>::with_caller(
			owner.clone(),
			VmBinaryModule::dummy(),
			alloc::vec::Vec::new(),
		)
		.expect("benchmark minter contract is deployed; qed")
		.address
	}

	fn set_unix_time(secs: u64) {
		// `pallet_timestamp` holds the clock in milliseconds, and its `set` is an inherent, so this
		// writes the value straight to storage.
		pallet_timestamp::Now::<Runtime>::put(secs.saturating_mul(1_000));
	}

	fn open_game_chain_channel(max_message_size: u32) {
		use cumulus_pallet_parachain_system::RelevantMessagingState;
		use cumulus_primitives_core::relay_chain::AbridgedHrmpChannel;

		let channel = AbridgedHrmpChannel {
			max_capacity: 1000,
			max_total_size: 1_000_000,
			max_message_size,
			msg_count: 0,
			total_size: 0,
			mqc_head: None,
		};
		let game_chain = ParaId::from(PEOPLE_ID);
		let mut messaging_state = RelevantMessagingState::<Runtime>::get().unwrap_or(
			cumulus_pallet_parachain_system::relay_state_snapshot::MessagingStateSnapshot {
				dmq_mqc_head: Default::default(),
				relay_dispatch_queue_remaining_capacity: Default::default(),
				ingress_channels: Vec::new(),
				egress_channels: Vec::new(),
			},
		);
		messaging_state.egress_channels.retain(|(id, _)| *id != game_chain);
		messaging_state.egress_channels.push((game_chain, channel));
		messaging_state.egress_channels.sort_by_key(|(id, _)| *id);
		RelevantMessagingState::<Runtime>::put(messaging_state);
	}
}

impl indiv_precompile_personhood::Config for Runtime {
	type Proof = indiv_pallet_alias_accounts::ProofOf<Runtime>;
	type PersonhoodResolver = AliasAccounts;
}

parameter_types! {
	/// XCM location + pallet index of the members-notifier instance publishing ring roots.
	pub RingRootsNotifierEndpoint: indiv_pallet_members_subscriber::types::NotifierEndpoint =
		indiv_pallet_members_subscriber::types::NotifierEndpoint {
			location: xcm::latest::Location::new(
				1,
				[xcm::latest::Junction::Parachain(PEOPLE_ID)],
			),
			// Matches `MembersNotifier` index in people-paseo `construct_runtime!`.
			pallet_index: 69,
		};
	pub MembersSubscriberSelfParaId: u32 = parachain_info::Pallet::<Runtime>::parachain_id().into();
}

/// Origin check restricted to the configured notifier sibling parachain (people-paseo).
pub struct EnsureNotifierSibling;
impl frame_support::traits::EnsureOrigin<RuntimeOrigin> for EnsureNotifierSibling {
	type Success = ();

	fn try_origin(o: RuntimeOrigin) -> Result<Self::Success, RuntimeOrigin> {
		match o.clone().into() {
			Ok(cumulus_pallet_xcm::Origin::SiblingParachain(id)) if u32::from(id) == PEOPLE_ID =>
				Ok(()),
			_ => Err(o),
		}
	}

	#[cfg(feature = "runtime-benchmarks")]
	fn try_successful_origin() -> Result<RuntimeOrigin, ()> {
		Ok(cumulus_pallet_xcm::Origin::SiblingParachain(PEOPLE_ID.into()).into())
	}
}

impl indiv_pallet_members_subscriber::Config for Runtime {
	type WeightInfo = weights::indiv_pallet_members_subscriber::WeightInfo<Runtime>;
	type Crypto = verifiable::ring::bandersnatch::BandersnatchVrfVerifiable;
	type XcmSender = xcm_config::XcmRouter;
	type RingRootsNotifier = RingRootsNotifierEndpoint;
	type SelfParaId = MembersSubscriberSelfParaId;
	type MaxMissingRootsPerCollection = ConstU32<255>;
	type MaxDeletedRingsPerCollection = ConstU32<100>;
	type MaxGapScanPerCall = ConstU32<32>;
	type GapScanCooldownSeconds = ConstU64<60>;
	// Entries removed per `purge_stale_ring_roots` call. Stale prefixes only appear after a
	// `clear_all_ring_data`, i.e. a notifier re-initialisation; there are none today
	// (`CurrentGeneration` is pinned at 0 by `MigrateV0ToV1`). Sized to bound one page's weight.
	type PurgePageSize = ConstU32<20>;
	// How long a superseded root keeps verifying, measured from its successor's source time.
	// 6 hours: long enough that a proof built against the root a client last saw still verifies
	// across a notifier update, short enough to bound how long a member removed from a ring can
	// keep proving membership. Interacts with `MaxRecentRootsPerRing` (3) — a root can also be
	// evicted from the sliding window before this elapses.
	// NOTE: seconds, not blocks — do not reach for the `HOURS` block constant here.
	type OldRootRetentionDuration = ConstU64<21_600>;
	type EnsureNotifierOrigin = EnsureNotifierSibling;
	type EnsureTerminationOrigin = EitherOfDiverse<EnsureRoot<AccountId>, EnsureNotifierSibling>;
	type MaxCollections = ConstU32<10>;
	type UnixTime = Timestamp;
	type ReplayCooldownSeconds = ConstU64<60>;
	type MaxUpdatesPerBatch = ConstU32<10>;
	type ReplayWarningThreshold = ConstU32<5>;
	type ReplayAbandonThreshold = ConstU32<10>;
	type MaxRecentRootsPerRing = ConstU32<3>;
	type OffchainWorkerInterval = ConstU32<1>;
}

#[cfg(feature = "runtime-benchmarks")]
impl indiv_pallet_members_subscriber::benchmarking::BenchmarkHelper<Runtime> for Runtime {
	fn init() {
		use cumulus_pallet_parachain_system::RelevantMessagingState;
		use cumulus_primitives_core::relay_chain::AbridgedHrmpChannel;

		// Timestamp advanced beyond `ReplayCooldownSeconds` (60s) so
		// `authorize_replay_missing_roots` passes the cooldown check.
		pallet_timestamp::Now::<Runtime>::put(120_000u64);

		// Faking an HRMP egress channel to the publisher parachain so benchmarks
		// exercising XCM replay-request sends do not fail with `NoChannel`.
		let channel = AbridgedHrmpChannel {
			max_capacity: 1000,
			max_total_size: 1_000_000,
			max_message_size: 100_000,
			msg_count: 0,
			total_size: 0,
			mqc_head: None,
		};
		let egress_channels = alloc::vec![(ParaId::from(PEOPLE_ID), channel)];
		let messaging_state =
			cumulus_pallet_parachain_system::relay_state_snapshot::MessagingStateSnapshot {
				dmq_mqc_head: Default::default(),
				relay_dispatch_queue_remaining_capacity: Default::default(),
				ingress_channels: Vec::new(),
				egress_channels,
			};
		RelevantMessagingState::<Runtime>::put(messaging_state);
	}

	fn mock_ring_root(seed: u32) -> indiv_pallet_members_subscriber::types::MembersOf<Runtime> {
		use indiv_support::genesis::ring_verifier_builder_params;
		use verifiable::{
			ring::{
				ark_vrf::suites::bandersnatch::BandersnatchSha512Ell2,
				bandersnatch::BandersnatchVrfVerifiable, RingDomainSize,
			},
			GenerateVerifiable,
		};

		type Crypto = BandersnatchVrfVerifiable;
		let domain = RingDomainSize::Domain11;
		let chunks = ring_verifier_builder_params::<BandersnatchSha512Ell2>(domain);

		let secret = Crypto::new_secret(alias_bench_entropy(seed));
		let member = Crypto::member_from_secret(&secret);

		let mut intermediate = Crypto::start_members(domain);
		Crypto::push_members(&mut intermediate, core::iter::once(member), |range| {
			Ok(chunks[range].to_vec())
		})
		.expect("push_members succeeds for a single member");
		Crypto::finish_members(intermediate)
	}
}

#[cfg(feature = "runtime-benchmarks")]
fn alias_bench_entropy(seed: u32) -> [u8; 32] {
	let mut entropy = [0u8; 32];
	entropy[..4].copy_from_slice(&seed.to_le_bytes());
	entropy
}

parameter_types! {
	pub const PeopleRingExponent: indiv_support::traits::RingExponent =
		indiv_support::traits::RingExponent::R2e9;
	pub const PeopleLiteRingExponent: indiv_support::traits::RingExponent =
		indiv_support::traits::RingExponent::R2e9;
}

#[cfg(feature = "runtime-benchmarks")]
const BENCH_ALIAS_CONTEXT: indiv_support::traits::Context = *b"pop:ah-bench-context            ";

impl indiv_pallet_alias_accounts::Config for Runtime {
	type WeightInfo = weights::indiv_pallet_alias_accounts::WeightInfo<Runtime>;
	type MemberService = MembersSubscriber;
	type UnixTime = Timestamp;
	type ProofValidityWindow = ConstU64<300>;
	// Replaces the pre-v0.3.1 `CleanupGracePeriod = 3600`. This must exceed
	// `MembersSubscriber`'s `OldRootRetentionDuration`, which on Paseo is 21_600 (6 h) rather
	// than upstream's 3_600 (1 h) — `pallet_alias_accounts`'s `integrity_test` asserts exactly
	// that, so the old 3_600 would panic the runtime at startup here even though it is fine
	// upstream. 90 days is upstream's value and clears Paseo's 6 h by a wide margin.
	type MappingRetention = ConstU64<{ 90 * 24 * 60 * 60 }>;
	type PeopleLiteRingExponent = PeopleLiteRingExponent;
	type PeopleRingExponent = PeopleRingExponent;
	type Fungibles = Assets;
	type PgasAssetId = PgasAssetId;
	// Root-only dynamic parameter, defaulting to `None`. See the parameter's own docs: `None`
	// keeps alias registration closed, which is the chain's behaviour today.
	type AliasFee = dynamic_params::alias_accounts::AliasFee;
	// Governance-tunable, and kept non-zero: a zero interval would divide by zero in the sweep.
	type OffchainWorkerInterval = indiv_support::parameters::AtLeastOne<
		dynamic_params::alias_accounts::StaleAliasSweepInterval,
	>;
	// A sweep verifies every mapping in the batch twice, once in `authorize` and once in the call,
	// and the pallet's `integrity_test` holds that pair to half of `Normal.max_extrinsic`. Stale
	// mappings arrive in bursts, one per member of a rebuilt ring, so a batch this size retires a
	// ring's worth over a few sweeps rather than one mapping per transaction.
	type MaxStaleAliasBatch = ConstU32<32>;
}

#[cfg(feature = "runtime-benchmarks")]
impl indiv_pallet_alias_accounts::benchmarking::BenchmarkHelper<Runtime> for Runtime {
	fn set_time(seconds: u64) {
		pallet_timestamp::Now::<Runtime>::put(seconds.saturating_mul(1_000));
	}

	/// Make `Config::AliasFee` return `Some(fee)`.
	///
	/// The fee is a root-only dynamic parameter now, not pallet storage, so the benchmark sets
	/// it through `pallet_parameters`. Benchmarks must exercise the paid registration path even
	/// though the production default is `None` (which keeps registration closed).
	/// The double `Some` is not a typo: the parameter's own type is `Option<Balance>`, and the
	/// setter takes an `Option` of that.
	fn set_alias_fee(fee: Balance) {
		pallet_parameters::Pallet::<Runtime>::set_parameter(
			RuntimeOrigin::root(),
			RuntimeParameters::AliasAccounts(dynamic_params::alias_accounts::Parameters::AliasFee(
				dynamic_params::alias_accounts::AliasFee,
				Some(Some(fee)),
			)),
		)
		.expect("root may set the alias fee");
	}

	fn allowed_context() -> indiv_support::traits::Context {
		BENCH_ALIAS_CONTEXT
	}

	fn mock_proof(
		seed: u32,
		context: indiv_support::traits::Context,
		msg: &[u8],
	) -> (indiv_pallet_alias_accounts::ProofOf<Runtime>, indiv_support::traits::Alias) {
		use verifiable::{
			ring::{bandersnatch::BandersnatchVrfVerifiable, RingDomainSize},
			GenerateVerifiable,
		};
		type Crypto = BandersnatchVrfVerifiable;

		let secret = Crypto::new_secret(alias_bench_entropy(seed));
		let member = Crypto::member_from_secret(&secret);

		let commitment = Crypto::open(RingDomainSize::Domain11, &member, core::iter::once(member))
			.expect("open succeeds for single-member ring");
		Crypto::create(commitment, &secret, &context[..], msg)
			.expect("create succeeds for valid commitment")
	}

	/// Seed a single-member Bandersnatch ring at `(identifier, ring_index)` in members-subscriber
	/// storage and return a real ring-VRF proof for that ring against `context` + `message`.
	fn create_proof_for_revision(
		identifier: &indiv_support::traits::Identifier,
		ring_index: indiv_support::traits::RingIndex,
		revision: indiv_support::traits::RevisionIndex,
		context: &indiv_support::traits::Context,
		message: &[u8],
	) -> indiv_pallet_alias_accounts::ProofOf<Runtime> {
		use indiv_support::genesis::ring_verifier_builder_params;
		use verifiable::{
			ring::{
				ark_vrf::suites::bandersnatch::BandersnatchSha512Ell2,
				bandersnatch::BandersnatchVrfVerifiable, RingDomainSize,
			},
			GenerateVerifiable,
		};

		type Crypto = BandersnatchVrfVerifiable;

		// Derive the domain from the runtime's configured exponent for this collection so
		// the proof's verifier params match what alias-accounts uses to validate.
		let ring_exponent = if identifier == indiv_support::traits::PEOPLE_LITE_IDENTIFIER {
			<Runtime as indiv_pallet_alias_accounts::Config>::PeopleLiteRingExponent::get()
		} else {
			<Runtime as indiv_pallet_alias_accounts::Config>::PeopleRingExponent::get()
		};
		let domain: RingDomainSize =
			ring_exponent.try_into().expect("RingExponent maps to RingDomainSize");
		let chunks = ring_verifier_builder_params::<BandersnatchSha512Ell2>(domain);

		let secret = Crypto::new_secret([42u8; 32]);
		let member = Crypto::member_from_secret(&secret);

		let mut intermediate = Crypto::start_members(domain);
		Crypto::push_members(&mut intermediate, core::iter::once(member), |range| {
			Ok(chunks[range].to_vec())
		})
		.expect("push_members succeeds for a single member");
		let root = Crypto::finish_members(intermediate);

		// The bench fills the sliding window with mock records before calling us; replace
		// the record matching `revision` with our real Bandersnatch commitment so
		// `verify_proof` against the bench-chosen target revision succeeds.
		indiv_pallet_members_subscriber::RingRoots::<Runtime>::mutate(
			(
				indiv_pallet_members_subscriber::CurrentGeneration::<Runtime>::get(),
				*identifier,
				ring_index,
			),
			|roots_opt| {
				let roots = roots_opt
					.as_mut()
					.expect("seed_ring populates RingRoots before create_proof_for_revision");
				let idx = roots
					.iter()
					.position(|r| r.revision == revision)
					.expect("requested revision must be present in seeded roots");
				roots[idx].root = root;
			},
		);
		indiv_pallet_members_subscriber::RingCollectionExponents::<Runtime>::insert(
			*identifier,
			ring_exponent,
		);

		let commitment = Crypto::open(domain, &member, core::iter::once(member)).expect("open");
		let (proof, _alias) =
			Crypto::create(commitment, &secret, &context[..], message).expect("create proof");
		proof
	}

	/// Idempotently creates the PGAS asset under `PgasAdmin` so paid-alias benchmarks have
	/// a destination for fee transfers.
	fn setup_pgas_asset() {
		use frame_support::traits::fungibles::{Create, Inspect};
		if !<Assets as Inspect<AccountId>>::asset_exists(PgasAssetId::get()) {
			<Assets as Create<AccountId>>::create(
				PgasAssetId::get(),
				PgasAdmin::get(),
				true,
				PgasMinBalance::get(),
			)
			.expect("create pgas asset");
		}
	}

	fn max_ring_revisions() -> u32 {
		<<Runtime as indiv_pallet_members_subscriber::Config>::MaxRecentRootsPerRing as Get<u32>>::get()
	}

	fn seed_ring(
		collection: indiv_support::traits::Identifier,
		ring: indiv_support::traits::RingIndex,
		revisions: u32,
		source_time: u64,
	) {
		use indiv_pallet_members_subscriber::types::RingCommitmentRecord;
		use sp_runtime::BoundedVec;

		let ring_exponent = if collection == *indiv_support::traits::PEOPLE_LITE_IDENTIFIER {
			<Runtime as indiv_pallet_alias_accounts::Config>::PeopleLiteRingExponent::get()
		} else {
			<Runtime as indiv_pallet_alias_accounts::Config>::PeopleRingExponent::get()
		};
		indiv_pallet_members_subscriber::RingCollectionExponents::<Runtime>::insert(
			collection,
			ring_exponent,
		);

		let mut roots: BoundedVec<
			RingCommitmentRecord<Runtime>,
			<Runtime as indiv_pallet_members_subscriber::Config>::MaxRecentRootsPerRing,
		> = BoundedVec::new();
		for i in 0..revisions {
			let root =
				<Runtime as indiv_pallet_members_subscriber::benchmarking::BenchmarkHelper<
					Runtime,
				>>::mock_ring_root(i);
			roots
				.try_push(RingCommitmentRecord {
					root,
					revision: i,
					source_time,
					source_sequence: 1,
				})
				.expect("revisions bounded by max_ring_revisions");
		}
		indiv_pallet_members_subscriber::Pallet::<Runtime>::set_current_ring_roots(
			&collection,
			ring,
			roots,
		);
	}
}

parameter_types! {
	pub const PgasPalletId: PalletId = PalletId(*b"py/pgas ");
	pub PgasAdmin: AccountId =
		AccountIdConversion::<AccountId>::into_account_truncating(&PgasPalletId::get());
	pub PgasAssetId: AssetIdForTrustBackedAssets = 2_000_000_000;
	pub PgasMinBalance: Balance = ExistentialDeposit::get() / 10;
	pub PgasClaimAmount: Balance = 5000 * PgasMinBalance::get();
}

impl indiv_pallet_pgas::Config for Runtime {
	type WeightInfo = weights::indiv_pallet_pgas::WeightInfo<Runtime>;
	type Suffix = NetworkSuffix;
	type MembershipProver = MembersSubscriber;
	type Clock = Timestamp;
	type Fungibles = Assets;
	type PgasAssetId = PgasAssetId;
	type PgasClaimAmount = PgasClaimAmount;
	type MaxClaimsPerPeriodPerPerson = ConstU32<100>;
	type MaxClaimsPerPeriodPerLitePerson = ConstU32<40>;
	type MaxPgasClaimRecordCleanupPerCall = ConstU32<20>;
	// Enough for setting an alias account.
	type MaxPgasClaimsPerBatch = ConstU32<5>;
	type PgasAdmin = PgasAdmin;
	type PgasMinBalance = PgasMinBalance;
	#[cfg(feature = "runtime-benchmarks")]
	type BenchmarkHelper = PgasBenchHelper;
}

impl pallet_pgas_allowance::Config for Runtime {
	type Assets = Assets;
	type PGASAssetId = PgasAssetId;
	// PGAS is a general Asset Hub fee asset, so every RuntimeCall may be paid with it.
	type CallFilter = frame_support::traits::Everything;
	type WeightInfo = weights::pallet_pgas_allowance::WeightInfo<Runtime>;

	#[cfg(feature = "runtime-benchmarks")]
	type BenchmarkHelper = PGASBenchmarkHelper;
}

#[cfg(feature = "runtime-benchmarks")]
pub struct PGASBenchmarkHelper;
#[cfg(feature = "runtime-benchmarks")]
impl pallet_pgas_allowance::BenchmarkHelperTrait<AccountId, AssetIdForTrustBackedAssets, Balance>
	for PGASBenchmarkHelper
{
	fn mint_pgas(who: &AccountId, asset_id: AssetIdForTrustBackedAssets, amount: Balance) {
		use frame_support::traits::tokens::fungibles::{Create, Inspect, Mutate};
		if !<Assets as Inspect<AccountId>>::asset_exists(asset_id) {
			<Assets as Create<AccountId>>::create(
				asset_id,
				PgasAdmin::get(),
				true,
				PgasMinBalance::get(),
			)
			.expect("create pgas asset");
		}
		<Assets as Mutate<AccountId>>::mint_into(asset_id, who, amount).unwrap();
	}
}

#[cfg(feature = "runtime-benchmarks")]
pub struct PgasBenchHelper;
#[cfg(feature = "runtime-benchmarks")]
impl indiv_pallet_pgas::benchmarking::BenchmarkHelper<Runtime> for PgasBenchHelper {
	fn set_time(now: core::time::Duration) {
		pallet_timestamp::Now::<Runtime>::put(now.as_millis() as u64);
	}

	/// Seed a single-member Bandersnatch ring at `(identifier, ring_index)` in members-subscriber
	/// storage and return a real ring-VRF proof for that ring against `contexts` + `message`.
	fn seed_and_create_proof(
		identifier: &indiv_support::traits::Identifier,
		ring_index: indiv_support::traits::RingIndex,
		contexts: &[indiv_support::traits::Context],
		message: &[u8],
	) -> indiv_pallet_pgas::ProofOf<Runtime> {
		use indiv_support::{
			crypto::{BandersnatchSuite, BandersnatchVrfVerifiable},
			genesis::ring_verifier_builder_params,
		};
		use verifiable::{ring::RingDomainSize, GenerateVerifiable};

		type Crypto = BandersnatchVrfVerifiable;
		let domain = RingDomainSize::Domain11;
		let chunks = ring_verifier_builder_params::<BandersnatchSuite>(domain);

		let secret = Crypto::new_secret([42u8; 32]);
		let member = Crypto::member_from_secret(&secret);

		let mut intermediate = Crypto::start_members(domain);
		Crypto::push_members(&mut intermediate, core::iter::once(member), |range| {
			Ok(chunks[range].to_vec())
		})
		.expect("push_members succeeds for a single member");
		let root = Crypto::finish_members(intermediate);

		let revision = 1u32;
		let record = indiv_pallet_members_subscriber::types::RingCommitmentRecord::<Runtime> {
			root,
			revision,
			source_time: pallet_timestamp::Now::<Runtime>::get() / 1_000,
			source_sequence: 1,
		};
		let mut roots: frame_support::BoundedVec<_, _> = Default::default();
		roots.try_push(record).expect("MaxRecentRootsPerRing > 0");
		indiv_pallet_members_subscriber::Pallet::<Runtime>::set_current_ring_roots(
			identifier, ring_index, roots,
		);
		indiv_pallet_members_subscriber::RingCollectionExponents::<Runtime>::insert(
			*identifier,
			indiv_support::traits::RingExponent::R2e9,
		);

		let commitment = Crypto::open(domain, &member, core::iter::once(member)).expect("open");
		let context_slices = contexts.iter().map(|c| &c[..]).collect::<alloc::vec::Vec<_>>();
		let (proof, _aliases) =
			Crypto::create_multi_context(commitment, &secret, &context_slices, message)
				.expect("create proof");
		proof
	}
}

/// Precompile address identifier (embedded at bytes [16..18] of the H160 address).
pub const ASSET_CONVERSION_PRECOMPILE: u16 = 0x0420;

// Create the runtime by composing the FRAME pallets that were previously configured.
construct_runtime!(
	pub enum Runtime
	{
		// System support stuff.
		System: frame_system = 0,
		ParachainSystem: cumulus_pallet_parachain_system = 1,
		// RandomnessCollectiveFlip = 2 removed
		Timestamp: pallet_timestamp = 3,
		ParachainInfo: parachain_info = 4,
		Preimage: pallet_preimage = 5,
		Scheduler: pallet_scheduler = 6,
		Parameters: pallet_parameters = 7,
		MultiBlockMigrations: pallet_migrations = 8,
		WeightReclaim: cumulus_pallet_weight_reclaim = 9,

		// Monetary stuff.
		Balances: pallet_balances = 10,
		TransactionPayment: pallet_transaction_payment = 11,
		AssetTxPayment: pallet_asset_conversion_tx_payment = 13,
		Vesting: pallet_vesting = 14,
		Claims: pallet_claims = 15,
		Dap: pallet_dap = 16,

		// Collator support. the order of these 5 are important and shall not change.
		Authorship: pallet_authorship = 20,
		CollatorSelection: pallet_collator_selection = 21,
		Session: pallet_session = 22,
		Aura: pallet_aura = 23,
		AuraExt: cumulus_pallet_aura_ext = 24,

		// XCM helpers.
		XcmpQueue: cumulus_pallet_xcmp_queue = 30,
		PolkadotXcm: pallet_xcm = 31,
		CumulusXcm: cumulus_pallet_xcm = 32,
		// DmpQueue: cumulus_pallet_dmp_queue = 33, removed
		ToKusamaXcmRouter: pallet_xcm_bridge_hub_router::<Instance1> = 34,
		MessageQueue: pallet_message_queue = 35,
		SnowbridgeSystemFrontend: snowbridge_pallet_system_frontend = 36,

		// Handy utilities.
		Utility: pallet_utility = 40,
		Multisig: pallet_multisig = 41,
		Proxy: pallet_proxy = 42,
		Indices: pallet_indices = 43,

		Assets: pallet_assets::<Instance1> = 50,
		Uniques: pallet_uniques = 51,
		Nfts: pallet_nfts = 52,
		ForeignAssets: pallet_assets::<Instance2> = 53,
		PoolAssets: pallet_assets::<Instance3> = 54,
		AssetConversion: pallet_asset_conversion = 55,
		AssetsFreezer: pallet_assets_freezer::<Instance1> = 56,
		AssetsHolder: pallet_assets_holder::<Instance1> = 57,
		Scarcity: indiv_pallet_scarcity = 58,
		Psm: pallet_psm = 59,

		// OpenGov stuff
		Treasury: pallet_treasury = 60,
		ConvictionVoting: pallet_conviction_voting = 61,
		Referenda: pallet_referenda = 62,
		Origins: pallet_custom_origins = 63,
		Whitelist: pallet_whitelist = 64,
		Bounties: pallet_bounties = 65,
		ChildBounties: pallet_child_bounties = 66,
		AssetRate: pallet_asset_rate = 67,
		MultiAssetBounties: pallet_multi_asset_bounties = 68,

		// State trie migration pallet, only temporary.
		StateTrieMigration: pallet_state_trie_migration = 70,

		// Staking in the 80s
		NominationPools: pallet_nomination_pools = 80,
		VoterList: pallet_bags_list::<Instance1> = 82,
		DelegatedStaking: pallet_delegated_staking = 83,
		StakingRcClient: pallet_staking_async_rc_client = 84,
		MultiBlockElection: pallet_election_provider_multi_block = 85,
		MultiBlockElectionVerifier: pallet_election_provider_multi_block::verifier = 86,
		MultiBlockElectionUnsigned: pallet_election_provider_multi_block::unsigned = 87,
		MultiBlockElectionSigned: pallet_election_provider_multi_block::signed = 88,
		Staking: pallet_staking_async = 89,

		// Individuality
		NftClaims: indiv_pallet_nft_claims = 96,
		MembersSubscriber: indiv_pallet_members_subscriber = 97,
		AliasAccounts: indiv_pallet_alias_accounts = 98,
		Pgas: indiv_pallet_pgas = 99,

		// Contracts
		Revive: pallet_revive = 100,
		AssetsPrecompiles: pallet_assets_precompiles::pallet = 101,
		AssetsPrecompilesPermit: pallet_assets_precompiles::permit::pallet = 102,
		VestingPrecompiles: pallet_vesting_precompiles::pallet = 103,

		// Individuality (continued)
		DotnsGateway: indiv_pallet_dotns_gateway = 152,
		OriginRestriction: indiv_pallet_origin_restriction = 153,
		// Index 154 matches upstream individuality v0.3.1's `next-asset-hub-paseo` and is
		// confirmed free in live Asset Hub metadata (spec 2_004_002).
		NetworkSuffix: indiv_pallet_network_suffix = 154,
		VerifySignature: pallet_verify_signature = 155,

		// Sudo.
		Sudo: pallet_sudo::{Pallet, Call, Storage, Event<T>, Config<T>} = 251,
		PgasAllowance: pallet_pgas_allowance = 252,

		// Asset Hub Migration in the 250s
		AhOps: pallet_ah_ops = 254,
		// AHM v2 migrator. Paseo has no live Coretime chain, so the Coretime side of the
		// migration (`pallet-ct-migrator`) runs here. Index 255 is what the relay chain's
		// `pallet-rc2-migrator` hardcodes for it (`CT_MIGRATOR_PALLET_INDEX`).
		#[cfg(all(feature = "ahm-v2", not(feature = "on-chain-release-build")))]
		CtMigrator: pallet_ct_migrator = 255,
		// TODO(ahm-v2): `RegistrarPara` and `HrmpPara` go here, closed until the migration is done
		// (`ahm_v2/lockdown.rs`).
	}
);

/// The address format for describing accounts.
pub type Address = sp_runtime::MultiAddress<AccountId, ()>;
/// Block type as expected by this runtime.
pub type Block = generic::Block<Header, UncheckedExtrinsic>;
/// A Block signed with a Justification
pub type SignedBlock = generic::SignedBlock<Block>;
/// BlockId type as expected by this runtime.
pub type BlockId = generic::BlockId<Block>;
/// The Individuality transaction extension pipeline version.
pub const INDIVIDUALITY_EXTENSION_VERSION: u8 = 1;

/// The frozen standard transaction extension pipeline version 0.
/// This follows the fellowship Asset Hub Polkadot runtime implementation.
pub type TxExtensionV0 = cumulus_pallet_weight_reclaim::StorageWeightReclaim<
	Runtime,
	(
		frame_system::AuthorizeCall<Runtime>,
		frame_system::CheckNonZeroSender<Runtime>,
		frame_system::CheckSpecVersion<Runtime>,
		frame_system::CheckTxVersion<Runtime>,
		frame_system::CheckGenesis<Runtime>,
		frame_system::CheckEra<Runtime>,
		frame_system::CheckNonce<Runtime>,
		frame_system::CheckWeight<Runtime>,
		pallet_asset_conversion_tx_payment::ChargeAssetTxPayment<Runtime>,
		pallet_claims::PrevalidateAttests<Runtime>,
		frame_metadata_hash_extension::CheckMetadataHash<Runtime>,
		pallet_revive::evm::tx_extension::SetOrigin<Runtime>,
	),
>;

/// The transaction extension pipeline version 1 carries the Individuality extensions.
/// This follows upstream `next-asset-hub-paseo` (fellowship Asset Hub Polkadot plus the Paseo
/// scarcity extension).
pub type TxExtensionV1 = cumulus_pallet_weight_reclaim::StorageWeightReclaim<
	Runtime,
	(
		// Origin modifiers
		(
			// Slot 0 is the unit extension, as upstream individuality keeps it after removing the
			// Paseo-only W3S `AuthorizeValueTransfer` gate: `UnitTransactionExtension` in
			// metadata.
			(),
			// Only general transactions can select V1.
			// A general transaction has no signed origin.
			// VerifySignature supplies one for ChargePGAS and signed calls.
			pallet_verify_signature::VerifySignature<Runtime>,
			indiv_pallet_scarcity::extension::AsScarcity<Runtime>,
			frame_system::AuthorizeCall<Runtime>,
			indiv_pallet_pgas::AsPgas<Runtime>,
			// `indiv_pallet_alias_accounts::AsRingAlias` was removed in individuality v0.3.1
			// along with the pallet's `#[pallet::origin]`. Dropping it changes the
			// transaction extension tuple, so `transaction_version` MUST be bumped in the same
			// release — see the `RuntimeVersion` above.
			indiv_pallet_dotns_gateway::AsDotnsGateway<Runtime>,
		),
		// General checks and operations
		indiv_pallet_origin_restriction::RestrictOrigin<Runtime>,
		frame_system::CheckNonZeroSender<Runtime>,
		frame_system::CheckSpecVersion<Runtime>,
		frame_system::CheckTxVersion<Runtime>,
		frame_system::CheckGenesis<Runtime>,
		frame_system::CheckEra<Runtime>,
		frame_system::CheckNonce<Runtime>,
		frame_system::CheckWeight<Runtime>,
		pallet_pgas_allowance::ChargePGAS<
			Runtime,
			pallet_asset_conversion_tx_payment::ChargeAssetTxPayment<Runtime>,
		>,
		pallet_claims::PrevalidateAttests<Runtime>,
		// Nested only to stay within the 12-element limit of `TransactionExtension`'s tuple impls.
		// A nested tuple encodes exactly like the flattened one.
		(
			frame_metadata_hash_extension::CheckMetadataHash<Runtime>,
			pallet_revive::evm::tx_extension::SetOrigin<Runtime>,
		),
	),
>;

/// The transaction extension pipelines a general transaction may select other than version 0.
pub type TxExtensionOtherVersions =
	sp_runtime::traits::PipelineAtVers<INDIVIDUALITY_EXTENSION_VERSION, TxExtensionV1>;

/// Default extensions applied to Ethereum transactions.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct EthExtraImpl;

impl pallet_revive::evm::runtime::EthExtra for EthExtraImpl {
	type Config = Runtime;
	type ExtensionV0 = TxExtensionV0;
	type ExtensionOtherVersions = TxExtensionOtherVersions;

	fn get_eth_extension(nonce: u32, tip: Balance) -> Self::ExtensionV0 {
		(
			frame_system::AuthorizeCall::<Runtime>::new(),
			frame_system::CheckNonZeroSender::<Runtime>::new(),
			frame_system::CheckSpecVersion::<Runtime>::new(),
			frame_system::CheckTxVersion::<Runtime>::new(),
			frame_system::CheckGenesis::<Runtime>::new(),
			frame_system::CheckMortality::from(generic::Era::Immortal),
			frame_system::CheckNonce::<Runtime>::from(nonce),
			frame_system::CheckWeight::<Runtime>::new(),
			pallet_asset_conversion_tx_payment::ChargeAssetTxPayment::<Runtime>::from(tip, None),
			pallet_claims::PrevalidateAttests::<Runtime>::new(),
			frame_metadata_hash_extension::CheckMetadataHash::<Runtime>::new(false),
			pallet_revive::evm::tx_extension::SetOrigin::<Runtime>::new_from_eth_transaction(),
		)
			.into()
	}
}

/// Builds a `TxExtensionV0` for the members-subscriber offchain worker, which submits
/// `replay_missing_roots` through `frame_system::AuthorizeCall`.
impl<LocalCall> frame_system::offchain::CreateAuthorizedTransaction<LocalCall> for Runtime
where
	RuntimeCall: From<LocalCall>,
{
	fn create_extension() -> Self::Extension {
		(
			frame_system::AuthorizeCall::<Runtime>::new(),
			frame_system::CheckNonZeroSender::<Runtime>::new(),
			frame_system::CheckSpecVersion::<Runtime>::new(),
			frame_system::CheckTxVersion::<Runtime>::new(),
			frame_system::CheckGenesis::<Runtime>::new(),
			frame_system::CheckEra::<Runtime>::from(generic::Era::Immortal),
			frame_system::CheckNonce::<Runtime>::from(0),
			frame_system::CheckWeight::<Runtime>::new(),
			pallet_asset_conversion_tx_payment::ChargeAssetTxPayment::<Runtime>::from(0, None),
			pallet_claims::PrevalidateAttests::<Runtime>::new(),
			frame_metadata_hash_extension::CheckMetadataHash::<Runtime>::new(false),
			pallet_revive::evm::tx_extension::SetOrigin::<Runtime>::default(),
		)
			.into()
	}
}

/// Unchecked extrinsic type as expected by this runtime.
pub type UncheckedExtrinsic =
	pallet_revive::evm::runtime::UncheckedExtrinsic<Address, Signature, EthExtraImpl>;

/// The extrinsic that [`UncheckedExtrinsic`] wraps.
/// Signed and version 0 general transactions use [`TxExtensionV0`].
/// General transactions of other versions use [`TxExtensionOtherVersions`].
pub type GenericUncheckedExtrinsic = generic::UncheckedExtrinsic<
	Address,
	RuntimeCall,
	Signature,
	TxExtensionV0,
	TxExtensionOtherVersions,
>;

/// Executive: handles dispatch to the various modules.
pub type Executive = frame_executive::Executive<
	Runtime,
	Block,
	frame_system::ChainContext<Runtime>,
	Runtime,
	AllPalletsWithSystem,
>;

#[cfg(feature = "runtime-benchmarks")]
pub struct AssetConversionTxHelper;

#[cfg(feature = "runtime-benchmarks")]
pub type AssetConversionAssetIdFor<T> = <T as pallet_asset_conversion_tx_payment::Config>::AssetId;

#[cfg(feature = "runtime-benchmarks")]
impl
	pallet_asset_conversion_tx_payment::BenchmarkHelperTrait<
		AccountId,
		AssetConversionAssetIdFor<Runtime>,
		AssetConversionAssetIdFor<Runtime>,
	> for AssetConversionTxHelper
{
	fn create_asset_id_parameter(
		seed: u32,
	) -> (AssetConversionAssetIdFor<Runtime>, AssetConversionAssetIdFor<Runtime>) {
		// Use a different parachain' foreign assets pallet so that the asset is indeed foreign.
		let asset_id = Location::new(
			1,
			[
				Junction::Parachain(3000),
				Junction::PalletInstance(53),
				Junction::GeneralIndex(seed.into()),
			],
		);
		(asset_id.clone(), asset_id)
	}

	fn setup_balances_and_pool(asset_id: AssetConversionAssetIdFor<Runtime>, account: AccountId) {
		use alloc::boxed::Box;
		use frame_support::{assert_ok, traits::fungibles::Mutate};

		assert_ok!(ForeignAssets::force_create(
			RuntimeOrigin::root(),
			asset_id.clone(),
			account.clone().into(), /* owner */
			true,                   /* is_sufficient */
			1,
		));

		let lp_provider = account.clone();
		use frame_support::traits::Currency;
		let _ = Balances::deposit_creating(&lp_provider, u64::MAX.into());
		assert_ok!(ForeignAssets::mint_into(asset_id.clone(), &lp_provider, u64::MAX.into()));

		let token_native = Box::new(DotLocation::get());
		let token_second = Box::new(asset_id);

		assert_ok!(AssetConversion::create_pool(
			RuntimeOrigin::signed(lp_provider.clone()),
			token_native.clone(),
			token_second.clone()
		));

		assert_ok!(AssetConversion::add_liquidity(
			RuntimeOrigin::signed(lp_provider.clone()),
			token_native,
			token_second,
			(u32::MAX / 8).into(), // 1 desired
			u32::MAX.into(),       // 2 desired
			1,                     // 1 min
			1,                     // 2 min
			lp_provider,
		));
	}
}

#[cfg(feature = "runtime-benchmarks")]
type StakingRcClientBench<T> = pallet_staking_async_rc_client::benchmarking::Pallet<T>;

#[cfg(feature = "runtime-benchmarks")]
mod benches {
	use super::*;
	use alloc::boxed::Box;
	use frame_support::assert_ok;
	use indiv_system_parachains_common::benchmarking::set_up_worst_case_authorized_alias;
	use paseo_runtime_constants::system_parachain::PeopleParaId;
	use system_parachains_constants::paseo::locations::PeopleLocation;

	frame_benchmarking::define_benchmarks!(
		[frame_system, SystemBench::<Runtime>]
		[frame_system_extensions, SystemExtensionsBench::<Runtime>]
		[pallet_assets, Local]
		[pallet_assets, Foreign]
		[pallet_assets, Pool]
		[pallet_assets_precompiles, AssetsPrecompiles]
		[pallet_asset_conversion, AssetConversion]
		[pallet_asset_conversion_tx_payment, AssetTxPayment]
		[pallet_balances, Balances]
		[pallet_indices, Indices]
		[pallet_message_queue, MessageQueue]
		[pallet_migrations, MultiBlockMigrations]
		[pallet_multisig, Multisig]
		[pallet_nfts, Nfts]
		[indiv_pallet_scarcity, Scarcity]
		[pallet_preimage, Preimage]
		[pallet_proxy, Proxy]
		[pallet_scheduler, Scheduler]
		[pallet_parameters, Parameters]
		[pallet_psm, Psm]
		[pallet_session, SessionBench::<Runtime>]
		[pallet_uniques, Uniques]
		[pallet_utility, Utility]
		[pallet_verify_signature, VerifySignature]
		[pallet_vesting, Vesting]
		[pallet_vesting_precompiles, VestingPrecompiles]
		[pallet_timestamp, Timestamp]
		[pallet_treasury, Treasury]
		[pallet_transaction_payment, TransactionPayment]
		[pallet_collator_selection, CollatorSelection]
		[cumulus_pallet_parachain_system, ParachainSystem]
		[cumulus_pallet_weight_reclaim, WeightReclaim]
		[cumulus_pallet_xcmp_queue, XcmpQueue]
		[pallet_conviction_voting, ConvictionVoting]
		[pallet_referenda, Referenda]
		[pallet_whitelist, Whitelist]
		[pallet_bounties, Bounties]
		[pallet_child_bounties, ChildBounties]
		[pallet_asset_rate, AssetRate]
		[pallet_multi_asset_bounties, MultiAssetBounties]
		[polkadot_runtime_common::claims, Claims]
		[pallet_ah_ops, AhOps]
		[pallet_pgas_allowance, PgasAllowance]
		[pallet_revive, Revive]

		// Individuality
		[indiv_pallet_alias_accounts, AliasAccounts]
		[indiv_pallet_dotns_gateway, DotnsGateway]
		[indiv_pallet_members_subscriber, MembersSubscriber]
		[indiv_pallet_network_suffix, NetworkSuffix]
		[indiv_pallet_nft_claims, NftClaims]
		[indiv_pallet_origin_restriction, OriginRestriction]
		[indiv_pallet_pgas, Pgas]

		// XCM
		[pallet_xcm, PalletXcmExtrinsicsBenchmark::<Runtime>]
		// Bridges
		[pallet_xcm_bridge_hub_router, ToKusama]
		[snowbridge_pallet_system_frontend, SnowbridgeSystemFrontend]
		// NOTE: Make sure you point to the individual modules below.
		[pallet_xcm_benchmarks::fungible, XcmBalances]
		[pallet_xcm_benchmarks::generic, XcmGeneric]

		// Staking
		[pallet_staking_async, Staking]
		[pallet_staking_async_rc_client, StakingRcClientBench::<Runtime>]
		[pallet_bags_list, VoterList]
		[pallet_dap, Dap]
		// DelegatedStaking has no calls
		[pallet_election_provider_multi_block, MultiBlockElection]
		[pallet_election_provider_multi_block::verifier, MultiBlockElectionVerifier]
		[pallet_election_provider_multi_block::unsigned, MultiBlockElectionUnsigned]
		[pallet_election_provider_multi_block::signed, MultiBlockElectionSigned]
	);

	use frame_benchmarking::BenchmarkError;

	use xcm::latest::prelude::{
		AccountId32, Asset, Assets as XcmAssets, Fungible, Here, InteriorLocation, Junction,
		Location, NetworkId, Parent, ParentThen, Response, XCM_VERSION,
	};

	impl frame_system_benchmarking::Config for Runtime {
		fn setup_set_code_requirements(code: &Vec<u8>) -> Result<(), BenchmarkError> {
			ParachainSystem::initialize_for_set_code_benchmark(code.len() as u32);
			Ok(())
		}

		fn verify_set_code() {
			System::assert_last_event(
				cumulus_pallet_parachain_system::Event::<Runtime>::ValidationFunctionStored.into(),
			);
		}
	}

	impl cumulus_pallet_session_benchmarking::Config for Runtime {
		fn generate_session_keys_and_proof(owner: Self::AccountId) -> (Self::Keys, Vec<u8>) {
			use frame_support::traits::fungible::Mutate;
			// Mint the key deposit on top of the balance the benchmark already funded.
			// TODO: Remove after https://github.com/paritytech/polkadot-sdk/issues/13336 is fixed.
			Balances::mint_into(&owner, SessionKeyDeposit::get())
				.expect("mint session key deposit");
			let keys = SessionKeys::generate(&owner.encode(), None);
			(keys.keys, keys.proof.encode())
		}
	}

	use pallet_xcm_benchmarks::asset_instance_from;
	use xcm_config::{DotLocation, MaxAssetsIntoHolding};

	parameter_types! {
		pub ExistentialDepositAsset: Option<Asset> = Some((
			DotLocation::get(),
			ExistentialDeposit::get()
		).into());
		pub const RandomParaId: ParaId = ParaId::new(43211234);
	}

	impl pallet_staking_async_rc_client::benchmarking::Config for Runtime {
		type DeliveryHelper = cumulus_primitives_utility::ToParentDeliveryHelper<
			xcm_config::XcmConfig,
			ExistentialDepositAsset,
			PriceForParentDelivery,
		>;

		fn account_to_location(account: Self::AccountId) -> Location {
			[AccountId32 { network: None, id: account.into() }].into()
		}

		fn generate_session_keys_and_proof(owner: Self::AccountId) -> (Vec<u8>, Vec<u8>) {
			use staking::RelayChainSessionKeys;
			let keys = RelayChainSessionKeys::generate(&owner.encode(), None);
			(keys.keys.encode(), keys.proof.encode())
		}

		fn setup_validator() -> Self::AccountId {
			use frame_benchmarking::account;
			use frame_support::traits::fungible::Mutate;

			let stash: Self::AccountId = account("validator", 0, 0);
			// Must be >= 2 * MinSetKeysBond (10_000 PAS) since we bond half.
			let balance = 20_000 * UNITS;

			let _ = Balances::mint_into(&stash, balance);

			assert_ok!(Staking::bond(
				RuntimeOrigin::signed(stash.clone()),
				balance / 2,
				pallet_staking_async::RewardDestination::Stash
			));
			assert_ok!(Staking::validate(
				RuntimeOrigin::signed(stash.clone()),
				pallet_staking_async::ValidatorPrefs::default()
			));

			stash
		}
	}

	impl pallet_xcm::benchmarking::Config for Runtime {
		type DeliveryHelper = (
			polkadot_runtime_common::xcm_sender::ToParachainDeliveryHelper<
				xcm_config::XcmConfig,
				ExistentialDepositAsset,
				PriceForSiblingParachainDelivery,
				RandomParaId,
				ParachainSystem,
			>,
			polkadot_runtime_common::xcm_sender::ToParachainDeliveryHelper<
				xcm_config::XcmConfig,
				ExistentialDepositAsset,
				PriceForSiblingParachainDelivery,
				PeopleParaId,
				ParachainSystem,
			>,
		);

		fn reachable_dest() -> Option<Location> {
			Some(PeopleLocation::get())
		}

		fn teleportable_asset_and_dest() -> Option<(Asset, Location)> {
			// Relay/native token can be teleported between AH and People.
			Some((
				Asset { fun: Fungible(ExistentialDeposit::get()), id: AssetId(Parent.into()) },
				PeopleLocation::get(),
			))
		}

		fn reserve_transferable_asset_and_dest() -> Option<(Asset, Location)> {
			// We get an account to create USDT and give it enough PAS to exist.
			let account = frame_benchmarking::whitelisted_caller();
			assert_ok!(<Balances as fungible::Mutate<_>>::mint_into(
				&account,
				ExistentialDeposit::get() + (1_000 * UNITS)
			));

			// We then create USDT.
			let usdt_id = 1984u32;
			let usdt_location =
				Location::new(0, [PalletInstance(50), GeneralIndex(usdt_id.into())]);
			assert_ok!(Assets::force_create(
				RuntimeOrigin::root(),
				usdt_id.into(),
				account.clone().into(),
				true,
				1
			));

			// And return USDT as the reserve transferable asset.
			Some((
				Asset { fun: Fungible(ExistentialDeposit::get()), id: AssetId(usdt_location) },
				ParentThen(Parachain(RandomParaId::get().into()).into()).into(),
			))
		}

		fn set_up_complex_asset_transfer() -> Option<(XcmAssets, u32, Location, Box<dyn FnOnce()>)>
		{
			// Transfer to People some local AH asset (local-reserve-transfer) while paying
			// fees using teleported native token.
			// (We don't care that Relay doesn't accept incoming unknown AH local asset)
			let dest = PeopleLocation::get();

			let fee_amount = ExistentialDeposit::get();
			let fee_asset: Asset = (Location::parent(), fee_amount).into();

			let who = frame_benchmarking::whitelisted_caller();
			// Give some multiple of the existential deposit
			let balance = fee_amount + ExistentialDeposit::get() * 1000;
			let _ = <Balances as frame_support::traits::Currency<_>>::make_free_balance_be(
				&who, balance,
			);
			// verify initial balance
			assert_eq!(Balances::free_balance(&who), balance);

			// set up local asset
			let asset_amount = 10u128;
			let initial_asset_amount = asset_amount * 10;
			let (asset_id, _, _) = pallet_assets::benchmarking::create_default_minted_asset::<
				Runtime,
				pallet_assets::Instance1,
			>(true, initial_asset_amount);
			let asset_location =
				Location::new(0, [PalletInstance(50), GeneralIndex(u32::from(asset_id).into())]);
			let transfer_asset: Asset = (asset_location, asset_amount).into();

			let assets: XcmAssets = vec![fee_asset.clone(), transfer_asset].into();
			let fee_index = if assets.get(0).unwrap().eq(&fee_asset) { 0 } else { 1 };

			// verify transferred successfully
			let verify = Box::new(move || {
				// verify native balance after transfer, decreased by transferred fee amount
				// (plus transport fees)
				assert!(Balances::free_balance(&who) <= balance - fee_amount);
				// verify asset balance decreased by exactly transferred amount
				assert_eq!(
					Assets::balance(asset_id.into(), &who),
					initial_asset_amount - asset_amount,
				);
			});
			Some((assets, fee_index as u32, dest, verify))
		}

		fn get_asset() -> Asset {
			use frame_support::traits::tokens::fungible;
			let account = frame_benchmarking::whitelisted_caller();
			assert_ok!(<Balances as fungible::Mutate<_>>::mint_into(
				&account,
				<Balances as fungible::Inspect<_>>::minimum_balance(),
			));
			let asset_id = 1984;
			assert_ok!(Assets::force_create(
				RuntimeOrigin::root(),
				asset_id.into(),
				account.into(),
				true,
				1u128,
			));
			let amount = 1_000_000u128;
			let asset_location =
				Location::new(0, [PalletInstance(50), GeneralIndex(asset_id.into())]);
			Asset { id: AssetId(asset_location), fun: Fungible(amount) }
		}

		fn get_assets(n: u32) -> XcmAssets {
			use frame_support::traits::tokens::fungible;
			let account: AccountId = frame_benchmarking::whitelisted_caller();
			assert_ok!(<Balances as fungible::Mutate<_>>::mint_into(
				&account,
				<Balances as fungible::Inspect<_>>::minimum_balance(),
			));
			let amount = 1_000_000u128;
			// Worst case: `n` distinct `ForeignAssets`. A full `Location` key books more proof
			// than a trust-backed asset id, and `AssetTransactors` matches them last.
			let assets = (0..n)
				.map(|i| {
					let asset_location = Location::new(
						1,
						[Parachain(3000), PalletInstance(53), GeneralIndex((1984 + i).into())],
					);
					assert_ok!(ForeignAssets::force_create(
						RuntimeOrigin::root(),
						asset_location.clone(),
						account.clone().into(),
						true,
						1u128,
					));
					Asset { id: AssetId(asset_location), fun: Fungible(amount) }
				})
				.collect::<Vec<_>>();
			assets.into()
		}

		fn batch_call(calls: Vec<RuntimeCall>) -> Option<RuntimeCall> {
			Some(RuntimeCall::Utility(pallet_utility::Call::batch { calls }))
		}

		/// `Multisig::as_multi_threshold_1`, a single-call dispatcher to nest calls with.
		fn wrap_call(call: RuntimeCall) -> Option<RuntimeCall> {
			Some(RuntimeCall::Multisig(pallet_multisig::Call::<Runtime>::as_multi_threshold_1 {
				other_signatories: Vec::new(),
				call: alloc::boxed::Box::new(call),
			}))
		}
	}

	impl pallet_xcm_benchmarks::Config for Runtime {
		type XcmConfig = xcm_config::XcmConfig;
		type AccountIdConverter = xcm_config::LocationToAccountId;
		type DeliveryHelper = polkadot_runtime_common::xcm_sender::ToParachainDeliveryHelper<
			xcm_config::XcmConfig,
			ExistentialDepositAsset,
			PriceForSiblingParachainDelivery,
			PeopleParaId,
			ParachainSystem,
		>;
		fn valid_destination() -> Result<Location, BenchmarkError> {
			Ok(PeopleLocation::get())
		}
		fn worst_case_holding(depositable_count: u32) -> xcm_executor::AssetsInHolding {
			use pallet_xcm_benchmarks::MockCredit;
			// A mix of fungible, non-fungible, and concrete assets.
			let holding_non_fungibles = MaxAssetsIntoHolding::get() / 2 - depositable_count;
			let holding_fungibles = holding_non_fungibles - 2; // -2 for two `iter::once` below
			let fungibles_amount: u128 = 100;

			let mut holding = xcm_executor::AssetsInHolding::new();

			// Add fungible assets with MockCredit
			for i in 0..holding_fungibles {
				holding.fungible.insert(
					AssetId(GeneralIndex(i as u128).into()),
					alloc::boxed::Box::new(MockCredit(fungibles_amount * (i + 1) as u128)),
				);
			}

			// Add two more fungible assets
			holding
				.fungible
				.insert(AssetId(Here.into()), alloc::boxed::Box::new(MockCredit(u128::MAX)));
			holding.fungible.insert(
				AssetId(DotLocation::get()),
				alloc::boxed::Box::new(MockCredit(1_000_000 * UNITS)),
			);

			// Add non-fungible assets
			for i in 0..holding_non_fungibles {
				holding
					.non_fungible
					.insert((AssetId(GeneralIndex(i as u128).into()), asset_instance_from(i)));
			}

			holding
		}
	}

	parameter_types! {
		pub TrustedTeleporter: Option<(Location, Asset)> = Some((
			PeopleLocation::get(),
			Asset { fun: Fungible(UNITS), id: AssetId(DotLocation::get()) },
		));
		pub const CheckedAccount: Option<(AccountId, xcm_builder::MintLocation)> = None;
		// AssetHubPaseo trusts AssetHubKusama as reserve for KSMs
		pub TrustedReserve: Option<(Location, Asset)> = Some({
			use frame_support::traits::tokens::fungible::{Inspect, Mutate};
			let ksm_id = xcm_config::bridging::to_kusama::KsmLocation::get();
			let ksm = Asset::from((ksm_id.clone(), 1000000000000_u128));
			let reserve = xcm_config::bridging::to_kusama::AssetHubKusama::get();
			let (account, _) = pallet_xcm_benchmarks::account_and_location::<Runtime>(1);
			assert_ok!(<Balances as Mutate<_>>::mint_into(
				&account,
				<Balances as Inspect<_>>::minimum_balance(),
			));
			// register foreign KSMs
			assert_ok!(ForeignAssets::force_create(
				RuntimeOrigin::root(),
				ksm_id.clone(),
				account.clone().into(),
				true,
				1u128,
			));
			let reserves = ForeignAssetReserveData { reserve, teleportable: false };
			// set trusted reserve
			assert_ok!(ForeignAssets::set_reserves(
				RuntimeOrigin::signed(account),
				ksm_id.clone(),
				vec![reserves.clone()].try_into().unwrap(),
			));
			(reserves.reserve, ksm)
		});
	}

	impl pallet_xcm_benchmarks::fungible::Config for Runtime {
		type TransactAsset = Balances;

		type CheckedAccount = CheckedAccount;
		type TrustedTeleporter = TrustedTeleporter;
		type TrustedReserve = TrustedReserve;

		fn get_asset() -> Asset {
			use frame_support::traits::tokens::fungible;
			let (account, _) = pallet_xcm_benchmarks::account_and_location::<Runtime>(1);
			assert_ok!(<Balances as fungible::Mutate<_>>::mint_into(
				&account,
				ExistentialDeposit::get(),
			));
			let asset_id = 1984;
			assert_ok!(Assets::force_create(
				RuntimeOrigin::root(),
				asset_id.into(),
				account.into(),
				true,
				1u128,
			));
			let amount = 1_000_000u128;
			let asset_location =
				Location::new(0, [PalletInstance(50), GeneralIndex(asset_id.into())]);
			Asset { id: AssetId(asset_location), fun: Fungible(amount) }
		}
	}

	impl pallet_xcm_benchmarks::generic::Config for Runtime {
		type TransactAsset = Balances;
		type RuntimeCall = RuntimeCall;

		fn worst_case_response() -> (u64, Response) {
			(0u64, Response::Version(Default::default()))
		}

		fn worst_case_asset_exchange() -> Result<(XcmAssets, XcmAssets), BenchmarkError> {
			let native_asset_location = Location::parent();
			let native_asset_id = AssetId(native_asset_location.clone());
			let (account, _) = pallet_xcm_benchmarks::account_and_location::<Runtime>(1);
			let origin = RuntimeOrigin::signed(account.clone());
			let asset_location = Location::new(1, [Junction::Parachain(2001)]);
			let asset_id = AssetId(asset_location.clone());

			// We set everything up, initial amounts, liquidity pools, liquidity...
			assert_ok!(<Balances as fungible::Mutate<_>>::mint_into(
				&account,
				ExistentialDeposit::get() + (2_000 * UNITS)
			));

			assert_ok!(ForeignAssets::force_create(
				RuntimeOrigin::root(),
				asset_location.clone(),
				account.clone().into(),
				true,
				1,
			));

			assert_ok!(ForeignAssets::mint(
				origin.clone(),
				asset_location.clone(),
				account.clone().into(),
				4_000 * UNITS,
			));

			assert_ok!(AssetConversion::create_pool(
				origin.clone(),
				native_asset_location.clone().into(),
				asset_location.clone().into(),
			));

			// 1 UNIT of the native asset is worth 2 UNITS of the foreign asset.
			assert_ok!(AssetConversion::add_liquidity(
				origin,
				native_asset_location.into(),
				asset_location.into(),
				1_000 * UNITS,
				2_000 * UNITS,
				1,
				1,
				account,
			));

			let give_assets: XcmAssets = (native_asset_id, 500 * UNITS).into();
			let receive_assets: XcmAssets = (asset_id, 660 * UNITS).into();

			Ok((give_assets, receive_assets))
		}

		fn universal_alias() -> Result<(Location, Junction), BenchmarkError> {
			xcm_config::bridging::BridgingBenchmarksHelper::prepare_universal_alias()
				.ok_or(BenchmarkError::Skip)
		}

		fn transact_origin_and_runtime_call() -> Result<(Location, RuntimeCall), BenchmarkError> {
			Ok((
				PeopleLocation::get(),
				frame_system::Call::remark_with_event { remark: vec![] }.into(),
			))
		}

		fn subscribe_origin() -> Result<Location, BenchmarkError> {
			Ok(PeopleLocation::get())
		}

		fn claimable_asset() -> Result<(Location, Location, XcmAssets), BenchmarkError> {
			let origin = PeopleLocation::get();
			let assets: XcmAssets = (AssetId(DotLocation::get()), 1_000 * UNITS).into();
			let ticket = Location { parents: 0, interior: Here };
			Ok((origin, ticket, assets))
		}

		fn worst_case_for_trader() -> Result<(Asset, WeightLimit), BenchmarkError> {
			Ok((
				Asset { id: AssetId(DotLocation::get()), fun: Fungible(1_000 * UNITS) },
				Limited(Weight::from_parts(5000, 5000)),
			))
		}

		fn unlockable_asset() -> Result<(Location, Location, Asset), BenchmarkError> {
			Err(BenchmarkError::Skip)
		}

		fn export_message_origin_and_destination(
		) -> Result<(Location, NetworkId, InteriorLocation), BenchmarkError> {
			Err(BenchmarkError::Skip)
		}

		fn alias_origin() -> Result<(Location, Location), BenchmarkError> {
			Ok(set_up_worst_case_authorized_alias::<Runtime>())
		}
	}

	use pallet_xcm_bridge_hub_router::benchmarking::Config as XcmBridgeHubRouterConfig;

	impl XcmBridgeHubRouterConfig<ToKusamaXcmRouterInstance> for Runtime {
		fn make_congested() {
			cumulus_pallet_xcmp_queue::bridging::suspend_channel_for_benchmarks::<Runtime>(
				xcm_config::bridging::SiblingBridgeHubParaId::get().into(),
			);
		}

		fn ensure_bridged_target_destination() -> Result<Location, BenchmarkError> {
			ParachainSystem::open_outbound_hrmp_channel_for_benchmarks_or_tests(
				xcm_config::bridging::SiblingBridgeHubParaId::get().into(),
			);
			let bridged_asset_hub = xcm_config::bridging::to_kusama::AssetHubKusama::get();
			PolkadotXcm::force_xcm_version(
				RuntimeOrigin::root(),
				Box::new(bridged_asset_hub.clone()),
				XCM_VERSION,
			)
			.map_err(|e| {
				log::error!(
					"Failed to dispatch `force_xcm_version({:?}, {:?}, {:?})`, error: {:?}",
					RuntimeOrigin::root(),
					bridged_asset_hub,
					XCM_VERSION,
					e
				);
				BenchmarkError::Stop("XcmVersion was not stored!")
			})?;
			Ok(bridged_asset_hub)
		}
	}

	pub use cumulus_pallet_session_benchmarking::Pallet as SessionBench;
	pub use frame_benchmarking::{BenchmarkBatch, BenchmarkList};
	pub use frame_support::traits::{StorageInfoTrait, WhitelistedStorageKeys};
	pub use frame_system_benchmarking::{
		extensions::Pallet as SystemExtensionsBench, Pallet as SystemBench,
	};
	pub use pallet_xcm::benchmarking::Pallet as PalletXcmExtrinsicsBenchmark;
	pub use pallet_xcm_bridge_hub_router::benchmarking::Pallet as XcmBridgeHubRouterBench;
	pub use sp_storage::TrackedStorageKey;

	pub type XcmBalances = pallet_xcm_benchmarks::fungible::Pallet<Runtime>;
	pub type XcmGeneric = pallet_xcm_benchmarks::generic::Pallet<Runtime>;

	pub type Local = pallet_assets::Pallet<Runtime, TrustBackedAssetsInstance>;
	pub type Foreign = pallet_assets::Pallet<Runtime, ForeignAssetsInstance>;
	pub type Pool = pallet_assets::Pallet<Runtime, PoolAssetsInstance>;

	pub type ToKusama = XcmBridgeHubRouterBench<Runtime, ToKusamaXcmRouterInstance>;
}

#[cfg(feature = "runtime-benchmarks")]
use benches::*;

pallet_revive::impl_runtime_apis_plus_revive_traits!(
	Runtime,
	Revive,
	Executive,
	EthExtraImpl,
	impl sp_consensus_aura::AuraApi<Block, AuraId> for Runtime {
		fn slot_duration() -> sp_consensus_aura::SlotDuration {
			sp_consensus_aura::SlotDuration::from_millis(SLOT_DURATION)
		}

		fn authorities() -> Vec<AuraId> {
			pallet_aura::Authorities::<Runtime>::get().into_inner()
		}
	}

	impl cumulus_primitives_core::RelayParentOffsetApi<Block> for Runtime {
		fn relay_parent_offset() -> u32 {
			RELAY_PARENT_OFFSET
		}

		fn max_claim_queue_offset() -> u8 {
			cumulus_pallet_parachain_system::Pallet::<Runtime>::max_claim_queue_offset()
		}
	}

	impl cumulus_primitives_aura::AuraUnincludedSegmentApi<Block> for Runtime {
		fn can_build_upon(
			included_hash: <Block as BlockT>::Hash,
			slot: cumulus_primitives_aura::Slot,
		) -> bool {
			ConsensusHook::can_build_upon(included_hash, slot)
		}
	}

	impl sp_api::Core<Block> for Runtime {
		fn version() -> RuntimeVersion {
			VERSION
		}

		fn execute_block(block: <Block as BlockT>::LazyBlock) {
			Executive::execute_block(block)
		}

		fn initialize_block(header: &<Block as BlockT>::Header) -> sp_runtime::ExtrinsicInclusionMode {
			Executive::initialize_block(header)
		}
	}

	impl sp_api::Metadata<Block> for Runtime {
		fn metadata() -> OpaqueMetadata {
			OpaqueMetadata::new(Runtime::metadata().into())
		}

		fn metadata_at_version(version: u32) -> Option<OpaqueMetadata> {
			Runtime::metadata_at_version(version)
		}

		fn metadata_versions() -> Vec<u32> {
			Runtime::metadata_versions()
		}
	}

	impl sp_block_builder::BlockBuilder<Block> for Runtime {
		fn apply_extrinsic(extrinsic: <Block as BlockT>::Extrinsic) -> ApplyExtrinsicResult {
			Executive::apply_extrinsic(extrinsic)
		}

		fn finalize_block() -> <Block as BlockT>::Header {
			Executive::finalize_block()
		}

		fn inherent_extrinsics(data: sp_inherents::InherentData) -> Vec<<Block as BlockT>::Extrinsic> {
			data.create_extrinsics()
		}

		fn check_inherents(
			block: <Block as BlockT>::LazyBlock,
			data: sp_inherents::InherentData,
		) -> sp_inherents::CheckInherentsResult {
			data.check_extrinsics(&block)
		}
	}

	impl sp_transaction_pool::runtime_api::TaggedTransactionQueue<Block> for Runtime {
		fn validate_transaction(
			source: TransactionSource,
			tx: <Block as BlockT>::Extrinsic,
			block_hash: <Block as BlockT>::Hash,
		) -> TransactionValidity {
			Executive::validate_transaction(source, tx, block_hash)
		}
	}

	impl sp_offchain::OffchainWorkerApi<Block> for Runtime {
		fn offchain_worker(header: &<Block as BlockT>::Header) {
			Executive::offchain_worker(header)
		}
	}

	impl sp_session::SessionKeys<Block> for Runtime {
		fn generate_session_keys(owner: Vec<u8>, seed: Option<Vec<u8>>) -> sp_session::OpaqueGeneratedSessionKeys {
			SessionKeys::generate(&owner, seed).into()
		}

		fn decode_session_keys(
			encoded: Vec<u8>,
		) -> Option<Vec<(Vec<u8>, KeyTypeId)>> {
			SessionKeys::decode_into_raw_public_keys(&encoded)
		}
	}

	impl frame_support::view_functions::runtime_api::RuntimeViewFunction<Block> for Runtime {
		fn execute_view_function(
			id: frame_support::view_functions::ViewFunctionId,
			input: Vec<u8>
		) -> Result<Vec<u8>, frame_support::view_functions::ViewFunctionDispatchError> {
			Runtime::execute_view_function(id, input)
		}
	}

	impl frame_system_rpc_runtime_api::AccountNonceApi<Block, AccountId, Nonce> for Runtime {
		fn account_nonce(account: AccountId) -> Nonce {
			System::account_nonce(account)
		}
	}

	impl pallet_transaction_payment_rpc_runtime_api::TransactionPaymentApi<Block, Balance> for Runtime {
		fn query_info(
			uxt: <Block as BlockT>::Extrinsic,
			len: u32,
		) -> pallet_transaction_payment_rpc_runtime_api::RuntimeDispatchInfo<Balance> {
			TransactionPayment::query_info(uxt, len)
		}
		fn query_fee_details(
			uxt: <Block as BlockT>::Extrinsic,
			len: u32,
		) -> pallet_transaction_payment::FeeDetails<Balance> {
			TransactionPayment::query_fee_details(uxt, len)
		}
		fn query_weight_to_fee(weight: Weight) -> Balance {
			TransactionPayment::weight_to_fee(weight)
		}
		fn query_length_to_fee(length: u32) -> Balance {
			TransactionPayment::length_to_fee(length)
		}
	}

	impl pallet_transaction_payment_rpc_runtime_api::TransactionPaymentCallApi<Block, Balance, RuntimeCall>
		for Runtime
	{
		fn query_call_info(
			call: RuntimeCall,
			len: u32,
		) -> pallet_transaction_payment::RuntimeDispatchInfo<Balance> {
			TransactionPayment::query_call_info(call, len)
		}
		fn query_call_fee_details(
			call: RuntimeCall,
			len: u32,
		) -> pallet_transaction_payment::FeeDetails<Balance> {
			TransactionPayment::query_call_fee_details(call, len)
		}
		fn query_weight_to_fee(weight: Weight) -> Balance {
			TransactionPayment::weight_to_fee(weight)
		}
		fn query_length_to_fee(length: u32) -> Balance {
			TransactionPayment::length_to_fee(length)
		}
	}

	impl xcm_runtime_apis::fees::XcmPaymentApi<Block> for Runtime {
		fn query_acceptable_payment_assets(xcm_version: xcm::Version) -> Result<Vec<VersionedAssetId>, XcmPaymentApiError> {
			let native_asset = xcm_config::DotLocation::get();
			// We accept the native asset to pay fees.
			let mut acceptable_assets = vec![AssetId(native_asset.clone())];
			// We also accept all assets in a pool with the native token.
			acceptable_assets.extend(
				assets_common::PoolAdapter::<Runtime>::get_assets_in_pool_with(native_asset)
				.map_err(|()| XcmPaymentApiError::VersionedConversionFailed)?
			);
			PolkadotXcm::query_acceptable_payment_assets(xcm_version, acceptable_assets)
		}

		fn query_weight_to_asset_fee(weight: Weight, asset: VersionedAssetId) -> Result<u128, XcmPaymentApiError> {
			use crate::xcm_config::XcmConfig;
			type Trader = <XcmConfig as xcm_executor::Config>::Trader;
			PolkadotXcm::query_weight_to_asset_fee::<Trader>(weight, asset)
		}

		fn query_xcm_weight(message: VersionedXcm<()>) -> Result<Weight, XcmPaymentApiError> {
			PolkadotXcm::query_xcm_weight(message)
		}

		fn query_delivery_fees(destination: VersionedLocation, message: VersionedXcm<()>, asset_id: VersionedAssetId) -> Result<VersionedAssets, XcmPaymentApiError> {
			PolkadotXcm::query_delivery_fees::<xcm_config::PoolAssetsExchanger>(destination, message, asset_id)
		}
	}

	impl xcm_runtime_apis::dry_run::DryRunApi<Block, RuntimeCall, RuntimeEvent, OriginCaller> for Runtime {
		fn dry_run_call(origin: OriginCaller, call: RuntimeCall, result_xcms_version: XcmVersion) -> Result<CallDryRunEffects<RuntimeEvent>, XcmDryRunApiError> {
			PolkadotXcm::dry_run_call::<Runtime, xcm_config::XcmRouter, OriginCaller, RuntimeCall>(origin, call, result_xcms_version)
		}

		fn dry_run_xcm(origin_location: VersionedLocation, xcm: VersionedXcm<RuntimeCall>) -> Result<XcmDryRunEffects<RuntimeEvent>, XcmDryRunApiError> {
			PolkadotXcm::dry_run_xcm::<xcm_config::XcmRouter>(origin_location, xcm)
		}
	}

	impl xcm_runtime_apis::conversions::LocationToAccountApi<Block, AccountId> for Runtime {
		fn convert_location(location: VersionedLocation) -> Result<
			AccountId,
			xcm_runtime_apis::conversions::Error
		> {
			xcm_runtime_apis::conversions::LocationToAccountHelper::<
				AccountId,
				xcm_config::LocationToAccountId,
			>::convert_location(location)
		}
	}

	impl xcm_runtime_apis::trusted_query::TrustedQueryApi<Block> for Runtime {
		fn is_trusted_reserve(asset: VersionedAsset, location: VersionedLocation) -> xcm_runtime_apis::trusted_query::XcmTrustedQueryResult {
			PolkadotXcm::is_trusted_reserve(asset, location)
		}
		fn is_trusted_teleporter(asset: VersionedAsset, location: VersionedLocation) -> xcm_runtime_apis::trusted_query::XcmTrustedQueryResult {
			PolkadotXcm::is_trusted_teleporter(asset, location)
		}
	}

	impl xcm_runtime_apis::authorized_aliases::AuthorizedAliasersApi<Block> for Runtime {
		fn authorized_aliasers(target: VersionedLocation) -> Result<
			Vec<xcm_runtime_apis::authorized_aliases::OriginAliaser>,
			xcm_runtime_apis::authorized_aliases::Error
		> {
			PolkadotXcm::authorized_aliasers(target)
		}
		fn is_authorized_alias(origin: VersionedLocation, target: VersionedLocation) -> Result<
			bool,
			xcm_runtime_apis::authorized_aliases::Error
		> {
			PolkadotXcm::is_authorized_alias(origin, target)
		}
	}

	impl assets_common::runtime_api::FungiblesApi<
		Block,
		AccountId,
	> for Runtime
	{
		fn query_account_balances(account: AccountId) -> Result<xcm::VersionedAssets, assets_common::runtime_api::FungiblesAccessError> {
			use assets_common::fungible_conversion::{convert, convert_balance};
			Ok([
				// collect pallet_balance
				{
					let balance = Balances::free_balance(account.clone());
					if balance > 0 {
						vec![convert_balance::<DotLocation, Balance>(balance)?]
					} else {
						vec![]
					}
				},
				// collect pallet_assets (TrustBackedAssets)
				convert::<_, _, _, _, TrustBackedAssetsConvertedConcreteId>(
					Assets::account_balances(account.clone())
						.iter()
						.filter(|(_, balance)| balance > &0)
				)?,
				// collect pallet_assets (ForeignAssets)
				convert::<_, _, _, _, ForeignAssetsConvertedConcreteId>(
					ForeignAssets::account_balances(account.clone())
						.iter()
						.filter(|(_, balance)| balance > &0)
				)?,
				// collect pallet_assets (PoolAssets)
				convert::<_, _, _, _, PoolAssetsConvertedConcreteId>(
					PoolAssets::account_balances(account)
					.iter()
					.filter(|(_, balance)| balance > &0)
				)?,
				// collect ... e.g. other tokens
			].concat().into())
		}
	}

	impl indiv_pallet_scarcity::runtime_api::ScarcityApi<Block> for Runtime {
		fn metadata_batch(
			queries: indiv_pallet_scarcity::runtime_api::MetadataQueries,
		) -> Vec<indiv_pallet_scarcity::runtime_api::MetadataLayers> {
			Scarcity::metadata_batch(queries)
		}
	}

	#[api_version(2)]
	impl indiv_pallet_nft_claims::runtime_api::NftClaimsApi<Block> for Runtime {
		fn preview_mints(
			queries: indiv_pallet_nft_claims::runtime_api::PreviewQueries,
		) -> Vec<indiv_pallet_nft_claims::runtime_api::PreviewOutcome> {
			NftClaims::preview_mints(queries)
		}

		fn credit_statuses(
			queries: indiv_pallet_nft_claims::runtime_api::CreditStatusQueries,
		) -> Vec<indiv_pallet_nft_claims::runtime_api::CreditStatus> {
			NftClaims::credit_statuses(queries)
		}
	}

	impl cumulus_primitives_core::CollectCollationInfo<Block> for Runtime {
		fn collect_collation_info(header: &<Block as BlockT>::Header) -> cumulus_primitives_core::CollationInfo {
			ParachainSystem::collect_collation_info(header)
		}
	}

	impl sp_genesis_builder::GenesisBuilder<Block> for Runtime {
		fn build_state(config: Vec<u8>) -> sp_genesis_builder::Result {
			build_state::<RuntimeGenesisConfig>(config)
		}

		fn get_preset(id: &Option<sp_genesis_builder::PresetId>) -> Option<Vec<u8>> {
			get_preset::<RuntimeGenesisConfig>(id, &genesis_config_presets::get_preset)
		}

		fn preset_names() -> Vec<sp_genesis_builder::PresetId> {
			genesis_config_presets::preset_names()
		}
	}

	impl pallet_asset_conversion::AssetConversionApi<Block, Balance, Location> for Runtime {
		fn quote_price_exact_tokens_for_tokens(
			asset1: Location,
			asset2: Location,
			amount: Balance,
			include_fee: bool,
		) -> Option<Balance> {
			AssetConversion::quote_price_exact_tokens_for_tokens(
				asset1,
				asset2,
				amount,
				include_fee,
			)
		}

		fn quote_price_tokens_for_exact_tokens(
			asset1: Location,
			asset2: Location,
			amount: Balance,
			include_fee: bool,
		) -> Option<Balance> {
			AssetConversion::quote_price_tokens_for_exact_tokens(
				asset1,
				asset2,
				amount,
				include_fee,
			)
		}

		fn get_reserves(
			asset1: Location,
			asset2: Location,
		) -> Option<(Balance, Balance)> {
			AssetConversion::get_reserves(asset1, asset2).ok()
		}
	}

	impl cumulus_primitives_core::GetParachainInfo<Block> for Runtime {
		fn parachain_id() -> ParaId {
			ParachainInfo::parachain_id()
		}
	}

	impl pallet_nomination_pools_runtime_api::NominationPoolsApi<
		Block,
		AccountId,
		Balance,
	> for Runtime {
		fn pending_rewards(member: AccountId) -> Balance {
			NominationPools::api_pending_rewards(member).unwrap_or_default()
		}

		fn points_to_balance(pool_id: PoolId, points: Balance) -> Balance {
			NominationPools::api_points_to_balance(pool_id, points)
		}

		fn balance_to_points(pool_id: PoolId, new_funds: Balance) -> Balance {
			NominationPools::api_balance_to_points(pool_id, new_funds)
		}

		fn pool_pending_slash(pool_id: PoolId) -> Balance {
			NominationPools::api_pool_pending_slash(pool_id)
		}

		fn member_pending_slash(member: AccountId) -> Balance {
			NominationPools::api_member_pending_slash(member)
		}

		fn pool_needs_delegate_migration(pool_id: PoolId) -> bool {
			NominationPools::api_pool_needs_delegate_migration(pool_id)
		}

		fn member_needs_delegate_migration(member: AccountId) -> bool {
			NominationPools::api_member_needs_delegate_migration(member)
		}

		fn member_total_balance(member: AccountId) -> Balance {
			NominationPools::api_member_total_balance(member)
		}

		fn pool_balance(pool_id: PoolId) -> Balance {
			NominationPools::api_pool_balance(pool_id)
		}

		fn pool_accounts(pool_id: PoolId) -> (AccountId, AccountId) {
			NominationPools::api_pool_accounts(pool_id)
		}
	}

	impl pallet_staking_runtime_api::StakingApi<Block, Balance, AccountId> for Runtime {
		fn nominations_quota(balance: Balance) -> u32 {
			Staking::api_nominations_quota(balance)
		}

		fn eras_stakers_page_count(era: sp_staking::EraIndex, account: AccountId) -> sp_staking::Page {
			Staking::api_eras_stakers_page_count(era, account)
		}

		fn pending_rewards(era: sp_staking::EraIndex, account: AccountId) -> bool {
			Staking::api_pending_rewards(era, account)
		}
	}

	impl system_parachains_common::apis::Inflation<Block> for Runtime {
		fn experimental_issuance_prediction_info() -> system_parachains_common::apis::InflationInfo {
			crate::staking::IssuanceCurve::impl_experimental_inflation_info()
		}
	}

	#[cfg(feature = "try-runtime")]
	impl frame_try_runtime::TryRuntime<Block> for Runtime {
		fn on_runtime_upgrade(checks: frame_try_runtime::UpgradeCheckSelect) -> (Weight, Weight) {
			let weight = Executive::try_runtime_upgrade(checks).unwrap();
			(weight, RuntimeBlockWeights::get().max_block)
		}

		fn execute_block(
			block: <Block as BlockT>::LazyBlock,
			state_root_check: bool,
			signature_check: bool,
			select: frame_try_runtime::TryStateSelect,
		) -> Weight {
			// NOTE: intentional unwrap: we don't want to propagate the error backwards, and want to
			// have a backtrace here.
			Executive::try_execute_block(block, state_root_check, signature_check, select).unwrap()
		}
	}

	#[cfg(feature = "runtime-benchmarks")]
	impl frame_benchmarking::Benchmark<Block> for Runtime {
		fn benchmark_metadata(extra: bool) -> (
			Vec<frame_benchmarking::BenchmarkList>,
			Vec<frame_support::traits::StorageInfo>,
		) {
			let mut list = Vec::<BenchmarkList>::new();
			list_benchmarks!(list, extra);

			let storage_info = AllPalletsWithSystem::storage_info();
			(list, storage_info)
		}

		fn dispatch_benchmark(
			config: frame_benchmarking::BenchmarkConfig
		) -> Result<Vec<frame_benchmarking::BenchmarkBatch>, alloc::string::String> {
			let whitelist: Vec<TrackedStorageKey> = AllPalletsWithSystem::whitelisted_storage_keys();
			let mut batches = Vec::<BenchmarkBatch>::new();
			let params = (&config, &whitelist);
			add_benchmarks!(params, batches);

			Ok(batches)
		}
	}
);

cumulus_pallet_parachain_system::register_validate_block! {
	Runtime = Runtime,
	BlockExecutor = cumulus_pallet_aura_ext::BlockExecutor::<Runtime, Executive>,
}

parameter_types! {
	// The deposit configuration for the singed migration. Specially if you want to allow any signed account to do the migration (see `SignedFilter`, these deposits should be high)
	pub const MigrationSignedDepositPerItem: Balance = CENTS;
	pub const MigrationSignedDepositBase: Balance = 2_000 * CENTS;
	pub const MigrationMaxKeyLen: u32 = 512;
}

impl pallet_state_trie_migration::Config for Runtime {
	type RuntimeEvent = RuntimeEvent;
	type Currency = Balances;
	type RuntimeHoldReason = RuntimeHoldReason;
	type SignedDepositPerItem = MigrationSignedDepositPerItem;
	type SignedDepositBase = MigrationSignedDepositBase;
	// An origin that can control the whole pallet: Should be the controller
	// of the migration.
	type ControlOrigin = EnsureSignedBy<MigControllerRoot, AccountId>;
	type SignedFilter = EnsureSignedBy<MigController, AccountId>;

	// Replace this with weight based on your runtime.
	type WeightInfo = pallet_state_trie_migration::weights::SubstrateWeight<Runtime>;

	type MaxKeyLen = MigrationMaxKeyLen;
}
// Statemint State Migration Controller account controlled by parity.io. Can trigger migration.
// See bot code https://github.com/paritytech/polkadot-scripts/blob/master/src/services/state_trie_migration.ts
ord_parameter_types! {
	pub const MigController: AccountId = AccountId::from(hex_literal::hex!("8458ed39dc4b6f6c7255f7bc42be50c2967db126357c999d44e12ca7ac80dc52"));
	pub const MigControllerRoot: AccountId = AccountId::from(hex_literal::hex!("8458ed39dc4b6f6c7255f7bc42be50c2967db126357c999d44e12ca7ac80dc52"));
}

#[cfg(test)]
mod tests {
	use super::*;
	use sp_runtime::traits::Zero;
	use sp_weights::WeightToFee as WeightToFeeT;

	type WeightToFee = PaseoWeightToFee<Runtime>;

	/// We can fit at least 1000 transfers in a block.
	#[test]
	fn sane_block_weight() {
		use pallet_balances::WeightInfo;
		let block = RuntimeBlockWeights::get().max_block;
		let base = RuntimeBlockWeights::get().get(DispatchClass::Normal).base_extrinsic;
		let transfer =
			base + weights::pallet_balances::WeightInfo::<Runtime>::transfer_allow_death();

		let fit = block.checked_div_per_component(&transfer).unwrap_or_default();
		assert!(fit >= 1000, "{fit} should be at least 1000");
	}

	/// The fee for one transfer is at most 1 CENT.
	#[test]
	fn sane_transfer_fee() {
		use pallet_balances::WeightInfo;
		let base = RuntimeBlockWeights::get().get(DispatchClass::Normal).base_extrinsic;
		let transfer =
			base + weights::pallet_balances::WeightInfo::<Runtime>::transfer_allow_death();

		let fee: Balance = WeightToFee::weight_to_fee(&transfer);
		assert!(fee <= CENTS, "{} MILLICENTS should be at most 1000", fee / MILLICENTS);
	}

	/// Weight is being charged for both dimensions.
	#[test]
	fn weight_charged_for_both_components() {
		let fee: Balance = WeightToFee::weight_to_fee(&Weight::from_parts(20_000, 0));
		assert!(!fee.is_zero(), "Charges for ref time");

		let fee: Balance = WeightToFee::weight_to_fee(&Weight::from_parts(0, 20_000));
		assert!(!fee.is_zero(), "Charges for proof size");
	}

	/// Filling up a block by proof size is at most 30 times more expensive than ref time.
	///
	/// This is just a sanity check.
	#[test]
	fn full_block_fee_ratio() {
		let block = RuntimeBlockWeights::get().max_block;
		let time_fee: Balance =
			WeightToFee::weight_to_fee(&Weight::from_parts(block.ref_time(), 0));
		let proof_fee: Balance =
			WeightToFee::weight_to_fee(&Weight::from_parts(0, block.proof_size()));

		let proof_o_time = proof_fee.checked_div(time_fee).unwrap_or_default();
		assert!(proof_o_time <= 30, "{proof_o_time} should be at most 30");
		let time_o_proof = time_fee.checked_div(proof_fee).unwrap_or_default();
		assert!(time_o_proof <= 30, "{time_o_proof} should be at most 30");
	}

	#[test]
	fn test_transasction_byte_fee_is_one_twentieth_of_relay() {
		let relay_tbf = paseo_runtime_constants::fee::TRANSACTION_BYTE_FEE;
		let parachain_tbf = TransactionByteFee::get();
		assert_eq!(relay_tbf / 20, parachain_tbf);
	}

	#[test]
	fn create_foreign_asset_deposit_is_equal_to_asset_hub_foreign_asset_pallet_deposit() {
		assert_eq!(
			bp_asset_hub_paseo::CreateForeignAssetDeposit::get(),
			ForeignAssetsAssetDeposit::get()
		);
	}

	#[test]
	fn ensure_key_ss58() {
		use frame_support::traits::SortedMembers;
		use sp_core::crypto::Ss58Codec;
		let acc =
			AccountId::from_ss58check("5F4EbSkZz18X36xhbsjvDNs6NuZ82HyYtq5UiJ1h9SBHJXZD").unwrap();
		assert_eq!(acc, MigController::sorted_members()[0]);
	}

	#[test]
	fn proxy_type_is_superset_works() {
		// Assets IS supertype of AssetOwner and AssetManager
		assert!(ProxyType::Assets.is_superset(&ProxyType::AssetOwner));
		assert!(ProxyType::Assets.is_superset(&ProxyType::AssetManager));
		// NonTransfer is NOT supertype of Any, Assets, AssetOwner and AssetManager
		assert!(!ProxyType::NonTransfer.is_superset(&ProxyType::Any));
		assert!(!ProxyType::NonTransfer.is_superset(&ProxyType::Assets));
		assert!(!ProxyType::NonTransfer.is_superset(&ProxyType::AssetOwner));
		assert!(!ProxyType::NonTransfer.is_superset(&ProxyType::AssetManager));
		// NonTransfer is supertype of remaining stuff
		assert!(ProxyType::NonTransfer.is_superset(&ProxyType::CancelProxy));
		assert!(ProxyType::NonTransfer.is_superset(&ProxyType::Collator));
		assert!(ProxyType::NonTransfer.is_superset(&ProxyType::Governance));
		assert!(ProxyType::NonTransfer.is_superset(&ProxyType::Staking));
		assert!(ProxyType::NonTransfer.is_superset(&ProxyType::StakingOperator));
		assert!(ProxyType::NonTransfer.is_superset(&ProxyType::NominationPools));
		assert!(ProxyType::NonTransfer.is_superset(&ProxyType::Auction));
		assert!(ProxyType::NonTransfer.is_superset(&ProxyType::ParaRegistration));
		// Staking IS supertype of StakingOperator
		assert!(ProxyType::Staking.is_superset(&ProxyType::StakingOperator));
		// A weaker proxy must NOT be able to mint a SafeSudo proxy; only Any is its superset.
		assert!(!ProxyType::NonTransfer.is_superset(&ProxyType::SafeSudo));
		assert!(ProxyType::Any.is_superset(&ProxyType::SafeSudo));
	}

	/// Every `is_superset` edge must be backed by the call filters, otherwise a proxy can
	/// escalate itself by adding a "subset" proxy that allows more calls.
	#[test]
	fn proxy_type_superset_relation_matches_call_filters() {
		use frame_support::traits::InstanceFilter;
		use sp_runtime::MultiAddress;

		let who = MultiAddress::Id(AccountId::from([0u8; 32]));
		let remark = RuntimeCall::System(frame_system::Call::remark { remark: vec![] });
		let calls = vec![
			remark.clone(),
			RuntimeCall::Balances(pallet_balances::Call::transfer_keep_alive {
				dest: who.clone(),
				value: 1,
			}),
			RuntimeCall::CollatorSelection(pallet_collator_selection::Call::leave_intent {}),
			RuntimeCall::Session(pallet_session::Call::purge_keys {}),
			RuntimeCall::Staking(pallet_staking_async::Call::chill {}),
			RuntimeCall::StakingRcClient(pallet_staking_async_rc_client::Call::purge_keys {
				max_delivery_and_remote_execution_fee: None,
			}),
			RuntimeCall::NominationPools(pallet_nomination_pools::Call::chill { pool_id: 0 }),
			RuntimeCall::Treasury(pallet_treasury::Call::check_status { index: 0 }),
			RuntimeCall::ConvictionVoting(pallet_conviction_voting::Call::remove_vote {
				class: None,
				index: 0,
			}),
			RuntimeCall::Utility(pallet_utility::Call::batch { calls: vec![] }),
			RuntimeCall::Multisig(pallet_multisig::Call::as_multi_threshold_1 {
				other_signatories: vec![],
				call: Box::new(remark),
			}),
			RuntimeCall::Proxy(pallet_proxy::Call::reject_announcement {
				delegate: who.clone(),
				call_hash: Default::default(),
			}),
			RuntimeCall::Proxy(pallet_proxy::Call::add_proxy {
				delegate: who.clone(),
				proxy_type: ProxyType::StakingOperator,
				delay: 0,
			}),
			RuntimeCall::Assets(TrustBackedAssetsCall::create {
				id: 1.into(),
				admin: who.clone(),
				min_balance: 1,
			}),
			RuntimeCall::Assets(TrustBackedAssetsCall::mint {
				id: 1.into(),
				beneficiary: who,
				amount: 1,
			}),
		];
		let proxy_types = [
			ProxyType::Any,
			ProxyType::NonTransfer,
			ProxyType::CancelProxy,
			ProxyType::Assets,
			ProxyType::AssetOwner,
			ProxyType::AssetManager,
			ProxyType::Collator,
			ProxyType::Governance,
			ProxyType::Staking,
			ProxyType::NominationPools,
			ProxyType::Auction,
			ProxyType::ParaRegistration,
			ProxyType::StakingOperator,
			ProxyType::SafeSudo,
		];

		for sup in &proxy_types {
			for sub in proxy_types.iter().filter(|sub| sup.is_superset(sub)) {
				for call in calls.iter().filter(|call| sub.filter(call)) {
					assert!(
						sup.filter(call),
						"{sup:?} is a superset of {sub:?}, but does not allow {call:?}"
					);
				}
			}
		}
	}

	#[test]
	fn safe_sudo_proxy_filter_works() {
		use alloc::boxed::Box;
		use frame_support::traits::InstanceFilter;

		let acc = || sp_runtime::MultiAddress::Id(AccountId::from([0u8; 32]));
		let set_key = || RuntimeCall::Sudo(pallet_sudo::Call::set_key { new: acc() });
		let remark = || RuntimeCall::System(frame_system::Call::remark { remark: vec![] });

		// Directly key-mutating / escalating / deferred calls are blocked.
		assert!(!ProxyType::SafeSudo.filter(&set_key()));
		assert!(!ProxyType::SafeSudo.filter(&RuntimeCall::Sudo(pallet_sudo::Call::remove_key {})));
		assert!(!ProxyType::SafeSudo
			.filter(&RuntimeCall::System(frame_system::Call::set_storage { items: vec![] })));
		assert!(!ProxyType::SafeSudo
			.filter(&RuntimeCall::System(frame_system::Call::kill_storage { keys: vec![] })));
		assert!(!ProxyType::SafeSudo.filter(&RuntimeCall::System(
			frame_system::Call::kill_prefix { prefix: vec![], subkeys: 0 }
		)));
		assert!(!ProxyType::SafeSudo.filter(&RuntimeCall::Proxy(pallet_proxy::Call::add_proxy {
			delegate: acc(),
			proxy_type: ProxyType::Any,
			delay: 0,
		})));
		assert!(!ProxyType::SafeSudo
			.filter(&RuntimeCall::Scheduler(pallet_scheduler::Call::cancel { when: 0, index: 0 })));

		// The same calls are still blocked when smuggled through wrappers.
		assert!(!ProxyType::SafeSudo
			.filter(&RuntimeCall::Sudo(pallet_sudo::Call::sudo { call: Box::new(set_key()) })));
		assert!(!ProxyType::SafeSudo.filter(&RuntimeCall::Sudo(pallet_sudo::Call::sudo_as {
			who: acc(),
			call: Box::new(set_key()),
		})));
		assert!(!ProxyType::SafeSudo.filter(&RuntimeCall::Utility(
			pallet_utility::Call::batch_all { calls: vec![remark(), set_key()] }
		)));
		// Deeply nested: sudo(batch_all([sudo(set_key)])).
		assert!(!ProxyType::SafeSudo.filter(&RuntimeCall::Sudo(pallet_sudo::Call::sudo {
			call: Box::new(RuntimeCall::Utility(pallet_utility::Call::batch_all {
				calls: vec![RuntimeCall::Sudo(pallet_sudo::Call::sudo {
					call: Box::new(set_key())
				})],
			})),
		})));

		// Ordinary sudo automation that never touches the key is allowed.
		assert!(ProxyType::SafeSudo.filter(&remark()));
		assert!(ProxyType::SafeSudo
			.filter(&RuntimeCall::Sudo(pallet_sudo::Call::sudo { call: Box::new(remark()) })));
		assert!(ProxyType::SafeSudo.filter(&RuntimeCall::Utility(
			pallet_utility::Call::batch_all { calls: vec![remark(), remark()] }
		)));

		// SafeSudo is deliberately "Any minus the sudo key": it still permits powerful Root
		// calls such as `Balances::force_transfer`, directly and via `sudo`. Only the sudo key
		// itself is protected — a leaked key can move funds but cannot lock us out of sudo.
		let force_transfer = || {
			RuntimeCall::Balances(pallet_balances::Call::force_transfer {
				source: acc(),
				dest: acc(),
				value: 1,
			})
		};
		assert!(ProxyType::SafeSudo.filter(&force_transfer()));
		assert!(ProxyType::SafeSudo.filter(&RuntimeCall::Sudo(pallet_sudo::Call::sudo {
			call: Box::new(force_transfer())
		})));
	}

	#[test]
	fn staking_operator_proxy_filter_works() {
		use frame_support::traits::InstanceFilter;

		// StakingOperator ALLOWS these calls:
		// - Staking::validate
		assert!(ProxyType::StakingOperator.filter(&RuntimeCall::Staking(
			pallet_staking_async::Call::validate {
				prefs: pallet_staking_async::ValidatorPrefs::default()
			}
		)));

		// - Staking::chill
		assert!(ProxyType::StakingOperator
			.filter(&RuntimeCall::Staking(pallet_staking_async::Call::chill {})));

		// - Staking::kick
		assert!(ProxyType::StakingOperator
			.filter(&RuntimeCall::Staking(pallet_staking_async::Call::kick { who: vec![] })));

		// - StakingRcClient::set_keys (session key management on Asset Hub)
		assert!(ProxyType::StakingOperator.filter(&RuntimeCall::StakingRcClient(
			pallet_staking_async_rc_client::Call::set_keys {
				keys: Default::default(),
				proof: Default::default(),
				max_delivery_and_remote_execution_fee: None,
			}
		)));

		// - StakingRcClient::purge_keys
		assert!(ProxyType::StakingOperator.filter(&RuntimeCall::StakingRcClient(
			pallet_staking_async_rc_client::Call::purge_keys {
				max_delivery_and_remote_execution_fee: None,
			}
		)));

		// - Utility batching calls
		assert!(ProxyType::StakingOperator
			.filter(&RuntimeCall::Utility(pallet_utility::Call::batch { calls: vec![] })));
		assert!(ProxyType::StakingOperator
			.filter(&RuntimeCall::Utility(pallet_utility::Call::batch_all { calls: vec![] })));
		assert!(ProxyType::StakingOperator
			.filter(&RuntimeCall::Utility(pallet_utility::Call::force_batch { calls: vec![] })));

		// - Utility non-batching calls are disallowed
		assert!(!ProxyType::StakingOperator.filter(&RuntimeCall::Utility(
			pallet_utility::Call::as_derivative {
				index: 0,
				call: Box::new(RuntimeCall::System(frame_system::Call::remark { remark: vec![] })),
			}
		)));
		assert!(!ProxyType::StakingOperator.filter(&RuntimeCall::Utility(
			pallet_utility::Call::dispatch_as {
				as_origin: Box::new(OriginCaller::system(frame_system::RawOrigin::Root)),
				call: Box::new(RuntimeCall::System(frame_system::Call::remark { remark: vec![] })),
			}
		)));
		assert!(!ProxyType::StakingOperator.filter(&RuntimeCall::Utility(
			pallet_utility::Call::with_weight {
				call: Box::new(RuntimeCall::System(frame_system::Call::remark { remark: vec![] })),
				weight: Default::default(),
			}
		)));

		// StakingOperator DISALLOWS these calls:
		// - Staking::bond_extra (cannot add more stake)
		assert!(!ProxyType::StakingOperator.filter(&RuntimeCall::Staking(
			pallet_staking_async::Call::bond_extra { max_additional: 1000 }
		)));

		// - Staking::unbond (cannot remove stake)
		assert!(!ProxyType::StakingOperator
			.filter(&RuntimeCall::Staking(pallet_staking_async::Call::unbond { value: 1000 })));

		// - Staking::rebond (cannot rebond)
		assert!(!ProxyType::StakingOperator
			.filter(&RuntimeCall::Staking(pallet_staking_async::Call::rebond { value: 1000 })));

		// - Staking::withdraw_unbonded (cannot withdraw)
		assert!(!ProxyType::StakingOperator.filter(&RuntimeCall::Staking(
			pallet_staking_async::Call::withdraw_unbonded { num_slashing_spans: 0 }
		)));

		// - Staking::set_payee (cannot redirect rewards)
		assert!(!ProxyType::StakingOperator.filter(&RuntimeCall::Staking(
			pallet_staking_async::Call::update_payee { controller: [0u8; 32].into() }
		)));

		// - Staking::nominate (cannot nominate)
		assert!(!ProxyType::StakingOperator.filter(&RuntimeCall::Staking(
			pallet_staking_async::Call::nominate { targets: vec![] }
		)));

		// - NominationPools calls
		assert!(!ProxyType::StakingOperator.filter(&RuntimeCall::NominationPools(
			pallet_nomination_pools::Call::join { amount: 1000, pool_id: 1 }
		)));

		// - VoterList calls
		assert!(!ProxyType::StakingOperator.filter(&RuntimeCall::VoterList(
			pallet_bags_list::Call::rebag {
				dislocated: sp_runtime::MultiAddress::Id(AccountId::from([0u8; 32])),
			}
		)));

		// - Session calls: set and purge keys
		assert!(!ProxyType::StakingOperator.filter(&RuntimeCall::Session(
			pallet_session::Call::set_keys {
				keys: SessionKeys {
					aura: AuraId::from(sp_core::sr25519::Public::from_raw([0u8; 32])),
				},
				proof: vec![],
			}
		)));
		assert!(!ProxyType::StakingOperator
			.filter(&RuntimeCall::Session(pallet_session::Call::purge_keys {})));

		// Verify Staking proxy allows everything that StakingOperator allows, plus more
		// Staking should allow bond_extra which StakingOperator doesn't
		assert!(ProxyType::Staking.filter(&RuntimeCall::Staking(
			pallet_staking_async::Call::bond_extra { max_additional: 1000 }
		)));

		// Staking should allow nominate which StakingOperator doesn't
		assert!(ProxyType::Staking.filter(&RuntimeCall::Staking(
			pallet_staking_async::Call::nominate { targets: vec![] }
		)));

		// Staking should also allow what StakingOperator allows
		assert!(ProxyType::Staking.filter(&RuntimeCall::Staking(
			pallet_staking_async::Call::validate {
				prefs: pallet_staking_async::ValidatorPrefs::default()
			}
		)));
		assert!(
			ProxyType::Staking.filter(&RuntimeCall::Staking(pallet_staking_async::Call::chill {}))
		);

		// Staking proxy allows StakingRcClient calls
		assert!(ProxyType::Staking.filter(&RuntimeCall::StakingRcClient(
			pallet_staking_async_rc_client::Call::set_keys {
				keys: Default::default(),
				proof: Default::default(),
				max_delivery_and_remote_execution_fee: None,
			}
		)));
		assert!(ProxyType::Staking.filter(&RuntimeCall::StakingRcClient(
			pallet_staking_async_rc_client::Call::purge_keys {
				max_delivery_and_remote_execution_fee: None,
			}
		)));

		// Staking proxy can add/remove StakingOperator proxies
		let delegate = sp_runtime::MultiAddress::Id(AccountId::from([1u8; 32]));
		assert!(ProxyType::Staking.filter(&RuntimeCall::Proxy(pallet_proxy::Call::add_proxy {
			delegate: delegate.clone(),
			proxy_type: ProxyType::StakingOperator,
			delay: 0,
		})));
		assert!(ProxyType::Staking.filter(&RuntimeCall::Proxy(pallet_proxy::Call::remove_proxy {
			delegate: delegate.clone(),
			proxy_type: ProxyType::StakingOperator,
			delay: 0,
		})));

		// But Staking proxy cannot add/remove other proxy types
		assert!(!ProxyType::Staking.filter(&RuntimeCall::Proxy(pallet_proxy::Call::add_proxy {
			delegate,
			proxy_type: ProxyType::Any,
			delay: 0,
		})));
	}

	#[test]
	fn governance_and_nontransfer_proxy_allow_multi_asset_bounties() {
		use frame_support::traits::InstanceFilter;
		use sp_runtime::MultiAddress;

		let call =
			RuntimeCall::MultiAssetBounties(pallet_multi_asset_bounties::Call::propose_curator {
				parent_bounty_id: 0,
				child_bounty_id: Some(0),
				curator: MultiAddress::Id(AccountId::from([0u8; 32])),
			});

		assert!(
			ProxyType::Governance.filter(&call),
			"Governance proxy must allow MultiAssetBounties::propose_curator",
		);
		assert!(
			ProxyType::NonTransfer.filter(&call),
			"NonTransfer proxy must allow MultiAssetBounties::propose_curator",
		);
	}

	#[test]
	fn call_filter_blocks_reap_stash() {
		let call = RuntimeCall::Staking(pallet_staking_async::Call::reap_stash {
			stash: AccountId::from([0u8; 32]),
			num_slashing_spans: 0,
		});
		assert!(!AllExceptReapStash::contains(&call));
	}

	#[test]
	fn call_filter_permits_other_staking_calls() {
		let bond = RuntimeCall::Staking(pallet_staking_async::Call::bond {
			value: 1_000_000_000_000,
			payee: pallet_staking_async::RewardDestination::Stash,
		});
		let validate = RuntimeCall::Staking(pallet_staking_async::Call::validate {
			prefs: pallet_staking_async::ValidatorPrefs::default(),
		});
		let chill = RuntimeCall::Staking(pallet_staking_async::Call::chill {});
		let chill_other = RuntimeCall::Staking(pallet_staking_async::Call::chill_other {
			stash: AccountId::from([0u8; 32]),
		});

		assert!(AllExceptReapStash::contains(&bond));
		assert!(AllExceptReapStash::contains(&validate));
		assert!(AllExceptReapStash::contains(&chill));
		assert!(AllExceptReapStash::contains(&chill_other));
	}

	/// The nomination-pools `with_era` bound (`MaxUnbondingPools`) must stay pinned at its
	/// historical maximum (32) across the `AreNominatorsSlashable` fast-unbond flip. A lower
	/// bound makes oversized historical sub-pools undecodable and destroys per-era unbonding
	/// accounting on the next `unbond`.
	///
	/// Since stable2609 the bound is a flat config value instead of the bonding duration plus
	/// `PostUnbondingPoolsWindow`, so the flip cannot shrink it. The post-unbonding window is now
	/// `MaxUnbondingPools - bonding_duration`. Paseo pins `NominatorFastUnbondDuration` to
	/// `BondingDuration` (28), so the window stays the legacy 4 in both flag states.
	#[test]
	fn nomination_pools_bound_survives_nominator_unslashable_flip() {
		use frame_support::traits::Get;
		use sp_staking::StakingInterface;

		sp_io::TestExternalities::new(Default::default()).execute_with(|| {
			// The bound the pallet actually uses for `SubPools::with_era`.
			let max_unbonding_pools =
				<<Runtime as pallet_nomination_pools::Config>::MaxUnbondingPools as Get<u32>>::get;

			// Pre-flip: nominators slashable, so the nominator bonding duration is the full
			// `BondingDuration`. Set explicitly rather than relying on the storage default so
			// the test pins both flag states itself.
			pallet_staking_async::AreNominatorsSlashable::<Runtime>::put(true);
			assert_eq!(<Staking as StakingInterface>::nominator_bonding_duration(), 28);
			assert_eq!(max_unbonding_pools(), 32);
			assert_eq!(
				max_unbonding_pools() - <Staking as StakingInterface>::nominator_bonding_duration(),
				4
			);

			// The flip: nominators become non-slashable. The nominator bonding duration does not
			// move, so neither the bound nor the post-unbonding window changes.
			pallet_staking_async::AreNominatorsSlashable::<Runtime>::put(false);
			assert_eq!(<Staking as StakingInterface>::nominator_bonding_duration(), 28);
			assert_eq!(max_unbonding_pools(), 32);
			assert_eq!(
				max_unbonding_pools() - <Staking as StakingInterface>::nominator_bonding_duration(),
				4
			);
		});
	}

	#[test]
	fn minter_abi_is_canonical() {
		let credit = [0x42u8; 32];
		let data = minter_call_data(0x0102_0304, credit);
		assert_eq!(data.len(), 68);
		// The Solidity selector for `mint(uint32,bytes32)`, pinned independently of the
		// keccak call that produces it.
		assert_eq!(&data[..4], &[0xb3, 0x18, 0x24, 0xf2]);
		assert_eq!(&data[4..32], &[0u8; 28]);
		assert_eq!(&data[32..36], &0x0102_0304u32.to_be_bytes());
		assert_eq!(&data[36..], &credit);
	}

	/// The selector reservation follows the collection's registration, and the contract ceiling
	/// carries revive's dispatch base on top of the metered limit.
	#[test]
	fn minter_selection_reservation_follows_the_registration() {
		use indiv_pallet_nft_claims::{
			CollectionMinter, CollectionMinters, CollectionSelector, ItemSelection,
		};

		sp_io::TestExternalities::default().execute_with(|| {
			let collection = 7u32;
			assert_eq!(NftClaimsCollectionSelector::max_weight(collection), Weight::zero());

			CollectionMinters::<Runtime>::insert(
				collection,
				CollectionMinter {
					owner: AccountId::new([1u8; 32]),
					selection: ItemSelection::Random,
				},
			);
			assert_eq!(NftClaimsCollectionSelector::max_weight(collection), Weight::zero());

			CollectionMinters::<Runtime>::insert(
				collection,
				CollectionMinter {
					owner: AccountId::new([1u8; 32]),
					selection: ItemSelection::Contract(sp_core::H160::zero()),
				},
			);
			assert_eq!(
				NftClaimsCollectionSelector::max_weight(collection),
				NftClaimsCollectionSelector::contract_max_weight()
			);
			// Above the metered limit in both dimensions, so a ceiling that drops the dispatch
			// base fails here.
			assert!(NftClaimsSelectorWeightLimit::get()
				.all_lt(NftClaimsCollectionSelector::contract_max_weight()));
		});
	}

	#[test]
	fn minter_return_must_be_one_canonical_u32_word() {
		let mut valid = [0u8; 32];
		valid[28..].copy_from_slice(&42u32.to_be_bytes());
		assert_eq!(decode_minter_item(&valid), Some(42));
		// Too short, too long and non-zero padding are all rejected.
		assert_eq!(decode_minter_item(&valid[..31]), None);
		assert_eq!(decode_minter_item(&[valid, valid].concat()), None);
		valid[0] = 1;
		assert_eq!(decode_minter_item(&valid), None);
	}
}
