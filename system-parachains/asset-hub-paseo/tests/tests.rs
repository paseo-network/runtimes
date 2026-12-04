// This file is part of Cumulus.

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

//! Tests for the Paseo Asset Hub (previously known as Statemint) chain.

use asset_hub_paseo_runtime::{
	genesis_config_presets::EXTERNAL_ASSET_ID,
	xcm_config::{
		bridging, Barrier, CheckingAccount, DotLocation, ExternalAssetLocation,
		LocationToAccountId, RelayChainLocation, StakingPot, TrustBackedAssetsPalletLocation,
		XcmConfig,
	},
	AllPalletsWithoutSystem, AssetConversion, AssetDeposit, Assets, Balances, Block, Dap,
	Executive, ExistentialDeposit, ForeignAssets, ForeignAssetsInstance, GenericUncheckedExtrinsic,
	MetadataDepositBase, MetadataDepositPerByte, ParachainSystem, PolkadotXcm, PoolAssets, Runtime,
	RuntimeCall, RuntimeEvent, RuntimeOrigin, SessionKeys, System, ToKusamaXcmRouterInstance,
	TrustBackedAssetsInstance, TxExtensionOtherVersions, TxExtensionV1, UncheckedExtrinsic,
	XcmpQueue, INDIVIDUALITY_EXTENSION_VERSION, SLOT_DURATION,
};
use asset_test_utils::{
	include_create_and_manage_foreign_assets_for_local_consensus_parachain_assets_works,
	include_teleports_for_foreign_assets_works, test_cases_over_bridge::TestBridgingConfig,
	CollatorSessionKey, CollatorSessionKeys, ExtBuilder, GovernanceOrigin, SlotDurations,
};
use codec::{Decode, Encode};
use frame_support::{
	assert_err, assert_ok,
	traits::{
		fungible::Inspect as FungibleInspect,
		fungibles::{
			Create, Inspect as FungiblesInspect, InspectEnumerable, Mutate as FungiblesMutate,
		},
		ContainsPair, OnIdle, ProcessMessageError,
	},
	weights::Weight,
};
use parachains_common::{AccountId, AssetIdForTrustBackedAssets, AuraId, Balance};
use paseo_runtime_constants::system_parachain::ASSET_HUB_ID;
use sp_consensus_aura::SlotDuration;
use sp_core::crypto::Ss58Codec;
use sp_keyring::Sr25519Keyring;
use sp_runtime::{
	generic,
	traits::{MaybeEquivalence, TransactionExtension},
	Either, MultiSignature, TryRuntimeError,
};
use system_parachains_constants::paseo::{
	consensus::RELAY_CHAIN_SLOT_DURATION_MILLIS, currency::UNITS,
	fee::WeightToFee as PaseoWeightToFee,
};
use xcm::latest::{
	prelude::{Assets as XcmAssets, *},
	AssetTransferFilter, WESTEND_GENESIS_HASH,
};
use xcm_builder::WithLatestLocationConverter;
use xcm_executor::traits::{Properties, ShouldExecute};
use xcm_runtime_apis::conversions::LocationToAccountHelper;

const ALICE: [u8; 32] = [1u8; 32];
const BOB: [u8; 32] = [2u8; 32];
const SOME_ASSET_ADMIN: [u8; 32] = [5u8; 32];

frame_support::parameter_types! {
	// Local OpenGov
	pub Governance: GovernanceOrigin<RuntimeOrigin> = GovernanceOrigin::Origin(RuntimeOrigin::root());
}

type AssetIdForTrustBackedAssetsConvertLatest =
	assets_common::AssetIdForTrustBackedAssetsConvert<TrustBackedAssetsPalletLocation>;
type RuntimeHelper = asset_test_utils::RuntimeHelper<Runtime, AllPalletsWithoutSystem>;
type WeightToFee = PaseoWeightToFee<Runtime>;

/// Builds a general V1 extrinsic from `tx_ext`. It enables `VerifySignature` with a signature of
/// `sender` over the extensions that follow it.
fn sign_v1(
	sender: Sr25519Keyring,
	call: RuntimeCall,
	mut tx_ext: TxExtensionV1,
) -> UncheckedExtrinsic {
	let (
		(_, _, scarcity, authorize, pgas, dotns),
		restrict,
		non_zero,
		spec,
		tx,
		genesis,
		era,
		nonce,
		weight,
		payment,
		claims,
		tail,
	) = tx_ext.0.clone();
	let rest_ext = (
		(scarcity, authorize, pgas, dotns),
		restrict,
		non_zero,
		spec,
		tx,
		genesis,
		era,
		nonce,
		weight,
		payment,
		claims,
		tail,
	);
	let message =
		(INDIVIDUALITY_EXTENSION_VERSION, &call, &rest_ext, &rest_ext.implicit().unwrap())
			.using_encoded(sp_io::hashing::blake2_256);
	tx_ext.0 .0 .1 = pallet_verify_signature::VerifySignature::<Runtime>::new_with_signature(
		MultiSignature::Sr25519(sender.sign(&message)),
		AccountId::from(sender.public()),
	);
	GenericUncheckedExtrinsic::from_parts(
		call,
		generic::Preamble::General(sp_runtime::traits::ExtensionVariant::Other(
			TxExtensionOtherVersions::new(tx_ext),
		)),
	)
	.into()
}

/// Creates a sufficient trust-backed asset `id` and a native pool for it, funded by `owner`.
/// A transaction can then pay its fee in the asset. `owner` needs native balance for the pool
/// deposits and liquidity.
fn create_asset_with_native_pool(id: AssetIdForTrustBackedAssets, owner: &AccountId) -> Location {
	let location = AssetIdForTrustBackedAssetsConvertLatest::convert_back(&id).unwrap();
	let liquidity = 100 * UNITS;
	assert_ok!(<Assets as Create<AccountId>>::create(id, owner.clone(), true, 1));
	assert_ok!(<Assets as FungiblesMutate<AccountId>>::mint_into(id, owner, 2 * liquidity));
	assert_ok!(AssetConversion::create_pool(
		RuntimeHelper::origin_of(owner.clone()),
		Box::new(DotLocation::get()),
		Box::new(location.clone())
	));
	assert_ok!(AssetConversion::add_liquidity(
		RuntimeHelper::origin_of(owner.clone()),
		Box::new(DotLocation::get()),
		Box::new(location.clone()),
		liquidity,
		liquidity,
		1,
		1,
		owner.clone()
	));
	location
}

/// Checks where a fee paid in a non-native asset goes. `construct` builds a signed remark from
/// the signer that pays its fee in the given asset. The fee is swapped to native and goes to the
/// collators' `StakingPot`, not to the DAP.
fn assert_asset_fee_goes_to_staking_pot(
	construct: impl Fn(Sr25519Keyring, RuntimeCall, Location) -> UncheckedExtrinsic,
) {
	let alice = AccountId::from(ALICE);
	let owner = AccountId::from(SOME_ASSET_ADMIN);
	let bob = AccountId::from(Sr25519Keyring::Bob.public());
	let buffer = pallet_dap::Pallet::<Runtime>::buffer_account();
	let staging = pallet_dap::Pallet::<Runtime>::staging_account();
	let ed = ExistentialDeposit::get();
	let asset_id = 1;

	ExtBuilder::<Runtime>::default()
		.with_collators(vec![alice.clone()])
		.with_session_keys(vec![(
			alice.clone(),
			alice,
			SessionKeys { aura: AuraId::from(sp_core::sr25519::Public::from_raw(ALICE)) },
		)])
		.with_balances(vec![
			(owner.clone(), 1_000 * UNITS),
			(bob.clone(), 100 * ed),
			(StakingPot::get(), ed),
			(buffer.clone(), ed),
			(staging.clone(), ed),
		])
		.with_para_id(ASSET_HUB_ID.into())
		.build()
		.execute_with(|| {
			let location = create_asset_with_native_pool(asset_id, &owner);
			let endowment = 10 * UNITS;
			assert_ok!(<Assets as FungiblesMutate<AccountId>>::mint_into(
				asset_id, &bob, endowment
			));

			let native = |who: &AccountId| <Balances as FungibleInspect<AccountId>>::balance(who);
			let bob_native_before = native(&bob);
			let pot_before = native(&StakingPot::get());
			let buffer_before = native(&buffer);
			let staging_before = native(&staging);
			let issuance_before = <Balances as FungibleInspect<AccountId>>::total_issuance();

			let call = RuntimeCall::System(frame_system::Call::remark { remark: vec![] });
			let xt = construct(Sr25519Keyring::Bob, call, location.clone());
			assert_ok!(Executive::apply_extrinsic(xt).unwrap());

			let paid = endowment - <Assets as FungiblesInspect<AccountId>>::balance(asset_id, &bob);
			assert!(paid > 0, "the fee should have been taken in the asset");
			assert_eq!(native(&bob), bob_native_before, "no native fee should have been taken");
			assert!(
				System::events().iter().any(|record| matches!(
					&record.event,
					RuntimeEvent::AssetTxPayment(
						pallet_asset_conversion_tx_payment::Event::AssetTxFeePaid {
							who, actual_fee, asset_id, ..
						}
					) if *who == bob && *actual_fee == paid && *asset_id == location
				)),
				"an AssetTxFeePaid event should report the asset fee"
			);
			assert!(native(&StakingPot::get()) > pot_before, "the swapped fee goes to the pot");

			<AllPalletsWithoutSystem as OnIdle<_>>::on_idle(System::block_number(), Weight::MAX);

			assert_eq!(native(&buffer), buffer_before, "the DAP buffer receives nothing");
			assert_eq!(native(&staging), staging_before, "the DAP staging receives nothing");
			assert_eq!(<Balances as FungibleInspect<AccountId>>::total_issuance(), issuance_before);
		});
}

fn collator_session_key(account: [u8; 32]) -> CollatorSessionKey<Runtime> {
	CollatorSessionKey::new(
		AccountId::from(account),
		AccountId::from(account),
		SessionKeys { aura: AuraId::from(sp_core::sr25519::Public::from_raw(account)) },
	)
}

fn collator_session_keys() -> CollatorSessionKeys<Runtime> {
	CollatorSessionKeys::default().add(collator_session_key(ALICE))
}

fn slot_durations() -> SlotDurations {
	SlotDurations {
		relay: SlotDuration::from_millis(RELAY_CHAIN_SLOT_DURATION_MILLIS.into()),
		para: SlotDuration::from_millis(SLOT_DURATION),
	}
}

#[test]
fn test_ed_is_one_hundredth_of_relay() {
	ExtBuilder::<Runtime>::default()
		.with_tracing()
		.with_collators(vec![AccountId::from(ALICE)])
		.with_session_keys(vec![(
			AccountId::from(ALICE),
			AccountId::from(ALICE),
			SessionKeys { aura: AuraId::from(sp_core::sr25519::Public::from_raw(ALICE)) },
		)])
		.build()
		.execute_with(|| {
			let relay_ed = paseo_runtime_constants::currency::EXISTENTIAL_DEPOSIT;
			let asset_hub_ed = ExistentialDeposit::get();
			assert_eq!(relay_ed / 100, asset_hub_ed);
		});
}

#[test]
fn test_assets_balances_api_works() {
	use assets_common::runtime_api::runtime_decl_for_fungibles_api::FungiblesApi;

	ExtBuilder::<Runtime>::default()
		.with_tracing()
		.with_collators(vec![AccountId::from(ALICE)])
		.with_session_keys(vec![(
			AccountId::from(ALICE),
			AccountId::from(ALICE),
			SessionKeys { aura: AuraId::from(sp_core::sr25519::Public::from_raw(ALICE)) },
		)])
		.build()
		.execute_with(|| {
			let local_asset_id = 1;
			let foreign_asset_id_location =
				Location::new(1, [Parachain(1234), GeneralIndex(12345)]);

			// check before
			assert_eq!(Assets::balance(local_asset_id, AccountId::from(ALICE)), 0);
			assert_eq!(
				ForeignAssets::balance(foreign_asset_id_location.clone(), AccountId::from(ALICE)),
				0
			);
			assert_eq!(Balances::free_balance(AccountId::from(ALICE)), 0);
			assert!(Runtime::query_account_balances(AccountId::from(ALICE))
				.unwrap()
				.try_as::<XcmAssets>()
				.unwrap()
				.is_none());

			// Drip some balance
			use frame_support::traits::fungible::Mutate;
			let some_currency = ExistentialDeposit::get();
			Balances::mint_into(&AccountId::from(ALICE), some_currency).unwrap();

			// We need root origin to create a sufficient asset
			let minimum_asset_balance = 3333333_u128;
			assert_ok!(Assets::force_create(
				RuntimeHelper::root_origin(),
				local_asset_id.into(),
				AccountId::from(ALICE).into(),
				true,
				minimum_asset_balance
			));

			// We first mint enough asset for the account to exist for assets
			assert_ok!(Assets::mint(
				RuntimeHelper::origin_of(AccountId::from(ALICE)),
				local_asset_id.into(),
				AccountId::from(ALICE).into(),
				minimum_asset_balance
			));

			// create foreign asset
			let foreign_asset_minimum_asset_balance = 3333333_u128;
			assert_ok!(ForeignAssets::force_create(
				RuntimeHelper::root_origin(),
				foreign_asset_id_location.clone(),
				AccountId::from(SOME_ASSET_ADMIN).into(),
				false,
				foreign_asset_minimum_asset_balance
			));

			// We first mint enough asset for the account to exist for assets
			assert_ok!(ForeignAssets::mint(
				RuntimeHelper::origin_of(AccountId::from(SOME_ASSET_ADMIN)),
				foreign_asset_id_location.clone(),
				AccountId::from(ALICE).into(),
				6 * foreign_asset_minimum_asset_balance
			));

			// check after
			assert_eq!(
				Assets::balance(local_asset_id, AccountId::from(ALICE)),
				minimum_asset_balance
			);
			assert_eq!(
				ForeignAssets::balance(foreign_asset_id_location.clone(), AccountId::from(ALICE)),
				6 * minimum_asset_balance
			);
			assert_eq!(Balances::free_balance(AccountId::from(ALICE)), some_currency);

			let result: XcmAssets = Runtime::query_account_balances(AccountId::from(ALICE))
				.unwrap()
				.try_into()
				.unwrap();
			assert_eq!(result.len(), 3);

			// check currency
			assert!(result.inner().iter().any(|asset| asset.eq(
				&assets_common::fungible_conversion::convert_balance::<DotLocation, Balance>(
					some_currency
				)
				.unwrap()
			)));
			// check trusted asset
			assert!(result.inner().iter().any(|asset| asset.eq(&(
				AssetIdForTrustBackedAssetsConvertLatest::convert_back(&local_asset_id).unwrap(),
				minimum_asset_balance
			)
				.into())));
			// check foreign asset
			assert!(result.inner().iter().any(|asset| asset.eq(&(
				WithLatestLocationConverter::convert_back(&foreign_asset_id_location).unwrap(),
				6 * foreign_asset_minimum_asset_balance
			)
				.into())));
		});
}

asset_test_utils::include_teleports_for_native_asset_works!(
	Runtime,
	AllPalletsWithoutSystem,
	XcmConfig,
	CheckingAccount,
	WeightToFee,
	ParachainSystem,
	collator_session_keys(),
	slot_durations(),
	ExistentialDeposit::get(),
	Box::new(|runtime_event_encoded: Vec<u8>| {
		match RuntimeEvent::decode(&mut &runtime_event_encoded[..]) {
			Ok(RuntimeEvent::PolkadotXcm(event)) => Some(event),
			_ => None,
		}
	}),
	1000
);

include_teleports_for_foreign_assets_works!(
	Runtime,
	AllPalletsWithoutSystem,
	XcmConfig,
	CheckingAccount,
	WeightToFee,
	ParachainSystem,
	LocationToAccountId,
	ForeignAssetsInstance,
	collator_session_keys(),
	slot_durations(),
	ExistentialDeposit::get(),
	Box::new(|runtime_event_encoded: Vec<u8>| {
		match RuntimeEvent::decode(&mut &runtime_event_encoded[..]) {
			Ok(RuntimeEvent::PolkadotXcm(event)) => Some(event),
			_ => None,
		}
	}),
	Box::new(|runtime_event_encoded: Vec<u8>| {
		match RuntimeEvent::decode(&mut &runtime_event_encoded[..]) {
			Ok(RuntimeEvent::XcmpQueue(event)) => Some(event),
			_ => None,
		}
	})
);

asset_test_utils::include_asset_transactor_transfer_with_local_consensus_currency_works!(
	Runtime,
	XcmConfig,
	collator_session_keys(),
	ExistentialDeposit::get(),
	Box::new(|| {
		assert!(Assets::asset_ids().collect::<Vec<_>>().is_empty());
		assert!(ForeignAssets::asset_ids().collect::<Vec<_>>().is_empty());
	}),
	Box::new(|| {
		assert!(Assets::asset_ids().collect::<Vec<_>>().is_empty());
		assert!(ForeignAssets::asset_ids().collect::<Vec<_>>().is_empty());
	})
);

asset_test_utils::include_asset_transactor_transfer_with_pallet_assets_instance_works!(
	asset_transactor_transfer_with_trust_backed_assets_works,
	Runtime,
	XcmConfig,
	TrustBackedAssetsInstance,
	AssetIdForTrustBackedAssets,
	AssetIdForTrustBackedAssetsConvertLatest,
	collator_session_keys(),
	ExistentialDeposit::get(),
	12345,
	Box::new(|| {
		assert!(ForeignAssets::asset_ids().collect::<Vec<_>>().is_empty());
	}),
	Box::new(|| {
		assert!(ForeignAssets::asset_ids().collect::<Vec<_>>().is_empty());
	})
);

asset_test_utils::include_asset_transactor_transfer_with_pallet_assets_instance_works!(
	asset_transactor_transfer_with_foreign_assets_works,
	Runtime,
	XcmConfig,
	ForeignAssetsInstance,
	Location,
	WithLatestLocationConverter<Location>,
	collator_session_keys(),
	ExistentialDeposit::get(),
	Location::new(1, [Parachain(1313), GeneralIndex(12345)]),
	Box::new(|| {
		assert!(Assets::asset_ids().collect::<Vec<_>>().is_empty());
	}),
	Box::new(|| {
		assert!(Assets::asset_ids().collect::<Vec<_>>().is_empty());
	})
);

include_create_and_manage_foreign_assets_for_local_consensus_parachain_assets_works!(
	Runtime,
	XcmConfig,
	WeightToFee,
	LocationToAccountId,
	ForeignAssetsInstance,
	Location,
	WithLatestLocationConverter<Location>,
	collator_session_keys(),
	ExistentialDeposit::get(),
	AssetDeposit::get(),
	MetadataDepositBase::get(),
	MetadataDepositPerByte::get(),
	Box::new(|pallet_asset_call| RuntimeCall::ForeignAssets(pallet_asset_call).encode()),
	Box::new(|runtime_event_encoded: Vec<u8>| {
		match RuntimeEvent::decode(&mut &runtime_event_encoded[..]) {
			Ok(RuntimeEvent::ForeignAssets(pallet_asset_event)) => Some(pallet_asset_event),
			_ => None,
		}
	}),
	Box::new(|| {
		assert!(Assets::asset_ids().collect::<Vec<_>>().is_empty());
		assert!(ForeignAssets::asset_ids().collect::<Vec<_>>().is_empty());
	}),
	Box::new(|| {
		assert!(Assets::asset_ids().collect::<Vec<_>>().is_empty());
		assert_eq!(ForeignAssets::asset_ids().collect::<Vec<_>>().len(), 1);
	})
);

fn erc20_transfer_log_emitters() -> Vec<sp_core::H160> {
	let transfer = sp_core::H256(sp_io::hashing::keccak_256(b"Transfer(address,address,uint256)"));
	System::events()
		.into_iter()
		.filter_map(|record| match record.event {
			RuntimeEvent::Revive(pallet_revive::Event::ContractEmitted {
				contract,
				topics,
				..
			}) if topics.first() == Some(&transfer) => Some(contract),
			_ => None,
		})
		.collect()
}

/// The address of the `ERC20` precompile with the given `prefix` for the asset with `index`.
fn erc20_precompile_address(index: u32, prefix: u16) -> sp_core::H160 {
	let mut address = [0u8; 20];
	address[..4].copy_from_slice(&index.to_be_bytes());
	address[16..18].copy_from_slice(&prefix.to_be_bytes());
	sp_core::H160(address)
}

/// The trust-backed and pool `pallet-assets` instances mirror their balance changes as ERC-20
/// `Transfer` logs, emitted from the address of the instance's `ERC20` precompile.
///
/// The `ERC20` precompile itself emits no `Transfer` log for a nonzero transfer. It relies on
/// `Erc20TransferLogsCallback` being the `CallbackHandle` of the instance, with the address prefix
/// of the instance's precompile.
///
/// A missing callback leaves the list of emitters empty, and a callback with another prefix fails
/// the address check. The expected prefixes are literals because changing a prefix moves the
/// address of every live token. The test does not call the precompiles, so it does not catch a
/// precompile registered with the wrong prefix or instance.
#[test]
fn asset_balance_changes_are_mirrored_as_erc20_transfer_logs() {
	ExtBuilder::<Runtime>::default()
		.with_collators(collator_session_keys().collators())
		.with_session_keys(collator_session_keys().session_keys())
		.build()
		.execute_with(|| {
			let owner = AccountId::from(ALICE);
			let recipient = AccountId::from(SOME_ASSET_ADMIN);
			let root = RuntimeHelper::root_origin;
			let signed = || RuntimeHelper::origin_of(owner.clone());

			// Trust-backed assets: A mint and a transfer are each mirrored once.
			let trust_backed_id: AssetIdForTrustBackedAssets = 11;
			assert_ok!(Assets::force_create(
				root(),
				trust_backed_id.into(),
				owner.clone().into(),
				true,
				1
			));
			System::reset_events();
			assert_ok!(Assets::mint(signed(), trust_backed_id.into(), owner.clone().into(), 1_000));
			assert_ok!(Assets::transfer(
				signed(),
				trust_backed_id.into(),
				recipient.clone().into(),
				100
			));
			assert_eq!(
				erc20_transfer_log_emitters(),
				vec![erc20_precompile_address(trust_backed_id, 0x0120); 2]
			);

			// Pool assets.
			let pool_id = 12;
			assert_ok!(PoolAssets::force_create(root(), pool_id, owner.clone().into(), true, 1));
			System::reset_events();
			assert_ok!(PoolAssets::mint(signed(), pool_id, owner.clone().into(), 1_000));
			assert_ok!(PoolAssets::transfer(signed(), pool_id, recipient.clone().into(), 100));
			assert_eq!(
				erc20_transfer_log_emitters(),
				vec![erc20_precompile_address(pool_id, 0x0320); 2]
			);
		});
}

fn bridging_to_asset_hub_kusama() -> TestBridgingConfig {
	PolkadotXcm::force_xcm_version(
		RuntimeOrigin::root(),
		Box::new(bridging::to_kusama::AssetHubKusama::get()),
		XCM_VERSION,
	)
	.expect("version saved!");
	TestBridgingConfig {
		bridged_network: bridging::to_kusama::KusamaNetwork::get(),
		local_bridge_hub_para_id: bridging::SiblingBridgeHubParaId::get(),
		local_bridge_hub_location: bridging::SiblingBridgeHub::get(),
		bridged_target_location: bridging::to_kusama::AssetHubKusama::get(),
	}
}

/* // FIXME @karol FAIL-CI
#[test]
fn limited_reserve_transfer_assets_for_native_asset_to_asset_hub_kusama_works() {
	use sp_runtime::traits::Get;

	asset_test_utils::test_cases_over_bridge::limited_reserve_transfer_assets_for_native_asset_works::<
		Runtime,
		AllPalletsWithoutSystem,
		XcmConfig,
		ParachainSystem,
		XcmpQueue,
		LocationToAccountId,
	>(
		collator_session_keys(),
		slot_durations(),
		ExistentialDeposit::get(),
		AccountId::from(ALICE),
		Box::new(|runtime_event_encoded: Vec<u8>| {
			match RuntimeEvent::decode(&mut &runtime_event_encoded[..]) {
				Ok(RuntimeEvent::PolkadotXcm(event)) => Some(event),
				_ => None,
			}
		}),
		Box::new(|runtime_event_encoded: Vec<u8>| {
			match RuntimeEvent::decode(&mut &runtime_event_encoded[..]) {
				Ok(RuntimeEvent::XcmpQueue(event)) => Some(event),
				_ => None,
			}
		}),
		bridging_to_asset_hub_kusama,
		WeightLimit::Unlimited,
		Some(XcmBridgeHubRouterFeeAssetId::get()),
		Some(TreasuryAccount::get()),
	)
} */

#[test]
fn reserve_transfer_native_asset_to_non_teleport_para_works() {
	asset_test_utils::test_cases::reserve_transfer_native_asset_to_non_teleport_para_works::<
		Runtime,
		AllPalletsWithoutSystem,
		XcmConfig,
		ParachainSystem,
		XcmpQueue,
		LocationToAccountId,
	>(
		collator_session_keys(),
		slot_durations(),
		ExistentialDeposit::get(),
		AccountId::from(ALICE),
		Box::new(|runtime_event_encoded: Vec<u8>| {
			match RuntimeEvent::decode(&mut &runtime_event_encoded[..]) {
				Ok(RuntimeEvent::PolkadotXcm(event)) => Some(event),
				_ => None,
			}
		}),
		Box::new(|runtime_event_encoded: Vec<u8>| {
			match RuntimeEvent::decode(&mut &runtime_event_encoded[..]) {
				Ok(RuntimeEvent::XcmpQueue(event)) => Some(event),
				_ => None,
			}
		}),
		WeightLimit::Unlimited,
	);
}

#[test]
fn report_bridge_status_from_xcm_bridge_router_for_kusama_works() {
	asset_test_utils::test_cases_over_bridge::report_bridge_status_from_xcm_bridge_router_works::<
		Runtime,
		AllPalletsWithoutSystem,
		XcmConfig,
		LocationToAccountId,
		ToKusamaXcmRouterInstance,
	>(
		collator_session_keys(),
		bridging_to_asset_hub_kusama,
		|| bp_asset_hub_paseo::build_congestion_message(Default::default(), true).into(),
		|| bp_asset_hub_paseo::build_congestion_message(Default::default(), false).into(),
	)
}

#[test]
fn test_report_bridge_status_call_compatibility() {
	// if this test fails, make sure `bp_asset_hub_kusama` has valid encoding
	assert_eq!(
		RuntimeCall::ToKusamaXcmRouter(pallet_xcm_bridge_hub_router::Call::report_bridge_status {
			bridge_id: Default::default(),
			is_congested: true,
		})
		.encode(),
		bp_asset_hub_paseo::Call::ToKusamaXcmRouter(
			bp_asset_hub_paseo::XcmBridgeHubRouterCall::report_bridge_status {
				bridge_id: Default::default(),
				is_congested: true,
			}
		)
		.encode()
	)
}

#[test]
fn check_sane_weight_report_bridge_status() {
	use pallet_xcm_bridge_hub_router::WeightInfo;
	let actual = <Runtime as pallet_xcm_bridge_hub_router::Config<
		ToKusamaXcmRouterInstance,
	>>::WeightInfo::report_bridge_status();
	let max_weight = bp_asset_hub_paseo::XcmBridgeHubRouterTransactCallMaxWeight::get();
	assert!(
		actual.all_lte(max_weight),
		"max_weight: {max_weight:?} should be adjusted to actual {actual:?}"
	);
}

#[test]
fn change_xcm_bridge_hub_router_base_fee_by_governance_works() {
	asset_test_utils::test_cases::change_storage_constant_by_governance_works::<
		Runtime,
		bridging::XcmBridgeHubRouterBaseFee,
		Balance,
	>(
		collator_session_keys(),
		1000,
		Governance::get(),
		|| {
			log::error!(
				target: "bridges::estimate",
				"`bridging::XcmBridgeHubRouterBaseFee` actual value: {} for runtime: {}",
				bridging::XcmBridgeHubRouterBaseFee::get(),
				<Runtime as frame_system::Config>::Version::get(),
			);
			(
				bridging::XcmBridgeHubRouterBaseFee::key().to_vec(),
				bridging::XcmBridgeHubRouterBaseFee::get(),
			)
		},
		|old_value| {
			if let Some(new_value) = old_value.checked_add(1) {
				new_value
			} else {
				old_value.checked_sub(1).unwrap()
			}
		},
	)
}

#[test]
fn change_xcm_bridge_hub_router_byte_fee_by_governance_works() {
	asset_test_utils::test_cases::change_storage_constant_by_governance_works::<
		Runtime,
		bridging::XcmBridgeHubRouterByteFee,
		Balance,
	>(
		collator_session_keys(),
		1000,
		Governance::get(),
		|| {
			(
				bridging::XcmBridgeHubRouterByteFee::key().to_vec(),
				bridging::XcmBridgeHubRouterByteFee::get(),
			)
		},
		|old_value| {
			if let Some(new_value) = old_value.checked_add(1) {
				new_value
			} else {
				old_value.checked_sub(1).unwrap()
			}
		},
	)
}

#[test]
fn change_xcm_bridge_hub_ethereum_base_fee_by_governance_works() {
	asset_test_utils::test_cases::change_storage_constant_by_governance_works::<
		Runtime,
		bridging::to_ethereum::BridgeHubEthereumBaseFee,
		Balance,
	>(
		collator_session_keys(),
		1000,
		Governance::get(),
		|| {
			(
				bridging::to_ethereum::BridgeHubEthereumBaseFee::key().to_vec(),
				bridging::to_ethereum::BridgeHubEthereumBaseFee::get(),
			)
		},
		|old_value| {
			if let Some(new_value) = old_value.checked_add(1) {
				new_value
			} else {
				old_value.checked_sub(1).unwrap()
			}
		},
	)
}

#[test]
fn location_conversion_works() {
	let alice_32 =
		AccountId32 { network: None, id: polkadot_core_primitives::AccountId::from(ALICE).into() };
	let bob_20 = AccountKey20 { network: None, key: [123u8; 20] };

	// the purpose of hardcoded values is to catch an unintended location conversion logic change.
	struct TestCase {
		description: &'static str,
		location: Location,
		expected_account_id_str: &'static str,
	}

	let test_cases = vec![
		// DescribeTerminus
		TestCase {
			description: "DescribeTerminus Parent",
			location: Location::new(1, Here),
			expected_account_id_str: "5Dt6dpkWPwLaH4BBCKJwjiWrFVAGyYk3tLUabvyn4v7KtESG",
		},
		TestCase {
			description: "DescribeTerminus Sibling",
			location: Location::new(1, [Parachain(1111)]),
			expected_account_id_str: "5Eg2fnssmmJnF3z1iZ1NouAuzciDaaDQH7qURAy3w15jULDk",
		},
		// DescribePalletTerminal
		TestCase {
			description: "DescribePalletTerminal Parent",
			location: Location::new(1, [PalletInstance(50)]),
			expected_account_id_str: "5CnwemvaAXkWFVwibiCvf2EjqwiqBi29S5cLLydZLEaEw6jZ",
		},
		TestCase {
			description: "DescribePalletTerminal Sibling",
			location: Location::new(1, [Parachain(1111), PalletInstance(50)]),
			expected_account_id_str: "5GFBgPjpEQPdaxEnFirUoa51u5erVx84twYxJVuBRAT2UP2g",
		},
		// DescribeAccountId32Terminal
		TestCase {
			description: "DescribeAccountId32Terminal Parent",
			location: Location::new(1, [alice_32]),
			expected_account_id_str: "5DN5SGsuUG7PAqFL47J9meViwdnk9AdeSWKFkcHC45hEzVz4",
		},
		TestCase {
			description: "DescribeAccountId32Terminal Sibling",
			location: Location::new(1, [Parachain(1111), alice_32]),
			expected_account_id_str: "5DGRXLYwWGce7wvm14vX1Ms4Vf118FSWQbJkyQigY2pfm6bg",
		},
		// DescribeAccountKey20Terminal
		TestCase {
			description: "DescribeAccountKey20Terminal Parent",
			location: Location::new(1, [bob_20]),
			expected_account_id_str: "5CJeW9bdeos6EmaEofTUiNrvyVobMBfWbdQvhTe6UciGjH2n",
		},
		TestCase {
			description: "DescribeAccountKey20Terminal Sibling",
			location: Location::new(1, [Parachain(1111), bob_20]),
			expected_account_id_str: "5CE6V5AKH8H4rg2aq5KMbvaVUDMumHKVPPQEEDMHPy3GmJQp",
		},
		// DescribeTreasuryVoiceTerminal
		TestCase {
			description: "DescribeTreasuryVoiceTerminal Parent",
			location: Location::new(1, [Plurality { id: BodyId::Treasury, part: BodyPart::Voice }]),
			expected_account_id_str: "5CUjnE2vgcUCuhxPwFoQ5r7p1DkhujgvMNDHaF2bLqRp4D5F",
		},
		TestCase {
			description: "DescribeTreasuryVoiceTerminal Sibling",
			location: Location::new(
				1,
				[Parachain(1111), Plurality { id: BodyId::Treasury, part: BodyPart::Voice }],
			),
			expected_account_id_str: "5G6TDwaVgbWmhqRUKjBhRRnH4ry9L9cjRymUEmiRsLbSE4gB",
		},
		// DescribeBodyTerminal
		TestCase {
			description: "DescribeBodyTerminal Parent",
			location: Location::new(1, [Plurality { id: BodyId::Unit, part: BodyPart::Voice }]),
			expected_account_id_str: "5EBRMTBkDisEXsaN283SRbzx9Xf2PXwUxxFCJohSGo4jYe6B",
		},
		TestCase {
			description: "DescribeBodyTerminal Sibling",
			location: Location::new(
				1,
				[Parachain(1111), Plurality { id: BodyId::Unit, part: BodyPart::Voice }],
			),
			expected_account_id_str: "5DBoExvojy8tYnHgLL97phNH975CyT45PWTZEeGoBZfAyRMH",
		},
	];

	for tc in test_cases {
		let expected = polkadot_core_primitives::AccountId::from_string(tc.expected_account_id_str)
			.expect("Invalid AccountId string");

		let got = LocationToAccountHelper::<polkadot_core_primitives::AccountId, LocationToAccountId>::convert_location(
			tc.location.into(),
		)
			.unwrap();

		assert_eq!(got, expected, "{}", tc.description);
	}
}

#[test]
fn xcm_payment_api_works() {
	parachains_runtimes_test_utils::test_cases::xcm_payment_api_with_native_token_works::<
		Runtime,
		RuntimeCall,
		RuntimeOrigin,
		Block,
		WeightToFee,
	>();
	asset_test_utils::test_cases::xcm_payment_api_with_pools_works::<
		Runtime,
		RuntimeCall,
		RuntimeOrigin,
		Block,
		WeightToFee,
	>();
	asset_test_utils::test_cases::xcm_payment_api_foreign_asset_pool_works::<
		Runtime,
		RuntimeCall,
		RuntimeOrigin,
		LocationToAccountId,
		Block,
		WeightToFee,
	>(ExistentialDeposit::get(), WESTEND_GENESIS_HASH);
}

#[test]
fn test_xcm_v4_to_v5_works() {
	// Test some common XCM location patterns to ensure V4 -> V5 compatibility
	let test_locations_v4 = vec![
		// Relay chain
		xcm::v4::Location::new(1, xcm::v4::Junctions::Here),
		// Sibling parachain
		xcm::v4::Location::new(1, [xcm::v4::Junction::Parachain(1000)]),
		// Asset on sibling parachain
		xcm::v4::Location::new(
			1,
			[
				xcm::v4::Junction::Parachain(1000),
				xcm::v4::Junction::PalletInstance(50),
				xcm::v4::Junction::GeneralIndex(1984),
			],
		),
		// Global consensus location
		xcm::v4::Location::new(
			1,
			[xcm::v4::Junction::GlobalConsensus(xcm::v4::NetworkId::Polkadot)],
		),
	];

	for v4_location in test_locations_v4 {
		// Test V4 -> V5 conversion
		let v5_location = xcm::v5::Location::try_from(v4_location.clone())
			.map_err(|_| TryRuntimeError::Other("Failed to convert V4 location to V5"))
			.unwrap();

		// Test that we can encode/decode V5 location
		let encoded = v5_location.encode();
		let decoded = xcm::v5::Location::decode(&mut &encoded[..])
			.map_err(|_| TryRuntimeError::Other("Failed to decode V5 location"))
			.unwrap();

		assert_eq!(v5_location, decoded, "V5 location encode/decode round-trip failed");

		// Test V4 encoded -> V5 decoded compatibility
		let encoded_v4 = v4_location.encode();
		let decoded_v5 = xcm::v5::Location::decode(&mut &encoded_v4[..])
			.map_err(|_| TryRuntimeError::Other("Failed to decode V4 encoded location as V5"))
			.unwrap();

		// try-from is compatible
		assert_eq!(
			decoded_v5, v5_location,
			"V4 encoded -> V5 decoded should match try_from conversion"
		);

		// encode/decode is compatible
		assert_eq!(encoded_v4, decoded_v5.encode(), "V4 encoded should match V5 re-encoded");
	}
}

#[test]
fn authorized_aliases_work() {
	ExtBuilder::<Runtime>::default()
		.with_tracing()
		.with_collators(vec![AccountId::from(ALICE)])
		.with_session_keys(vec![(
			AccountId::from(ALICE),
			AccountId::from(ALICE),
			SessionKeys { aura: AuraId::from(sp_core::sr25519::Public::from_raw(ALICE)) },
		)])
		.build()
		.execute_with(|| {
			use frame_support::traits::fungible::Mutate;
			let alice: AccountId = ALICE.into();
			let local_alice = Location::new(0, AccountId32 { network: None, id: ALICE });
			let alice_on_sibling_para =
				Location::new(1, [Parachain(42), AccountId32 { network: None, id: ALICE }]);
			let alice_on_relay = Location::new(1, AccountId32 { network: None, id: ALICE });
			let bob_on_relay = Location::new(1, AccountId32 { network: None, id: [42_u8; 32] });

			assert_ok!(Balances::mint_into(&alice, 2 * UNITS));

			// neither `alice_on_sibling_para`, `alice_on_relay`, `bob_on_relay` are allowed to
			// alias into `local_alice`
			for aliaser in [&alice_on_sibling_para, &alice_on_relay, &bob_on_relay] {
				assert!(!<XcmConfig as xcm_executor::Config>::Aliasers::contains(
					aliaser,
					&local_alice
				));
			}

			// Alice explicitly authorizes `alice_on_sibling_para` to alias her local account
			assert_ok!(PolkadotXcm::add_authorized_alias(
				RuntimeHelper::origin_of(alice.clone()),
				Box::new(alice_on_sibling_para.clone().into()),
				None
			));

			// `alice_on_sibling_para` now explicitly allowed to alias into `local_alice`
			assert!(<XcmConfig as xcm_executor::Config>::Aliasers::contains(
				&alice_on_sibling_para,
				&local_alice
			));
			// as expected, `alice_on_relay` and `bob_on_relay` still can't alias into `local_alice`
			for aliaser in [&alice_on_relay, &bob_on_relay] {
				assert!(!<XcmConfig as xcm_executor::Config>::Aliasers::contains(
					aliaser,
					&local_alice
				));
			}

			// Alice explicitly authorizes `alice_on_relay` to alias her local account
			assert_ok!(PolkadotXcm::add_authorized_alias(
				RuntimeHelper::origin_of(alice.clone()),
				Box::new(alice_on_relay.clone().into()),
				None
			));
			// Now both `alice_on_relay` and `alice_on_sibling_para` can alias into her local
			// account
			for aliaser in [&alice_on_relay, &alice_on_sibling_para] {
				assert!(<XcmConfig as xcm_executor::Config>::Aliasers::contains(
					aliaser,
					&local_alice
				));
			}

			// Alice removes authorization for `alice_on_relay` to alias her local account
			assert_ok!(PolkadotXcm::remove_authorized_alias(
				RuntimeHelper::origin_of(alice.clone()),
				Box::new(alice_on_relay.clone().into())
			));

			// `alice_on_relay` no longer allowed to alias into `local_alice`
			assert!(!<XcmConfig as xcm_executor::Config>::Aliasers::contains(
				&alice_on_relay,
				&local_alice
			));

			// `alice_on_sibling_para` still allowed to alias into `local_alice`
			assert!(<XcmConfig as xcm_executor::Config>::Aliasers::contains(
				&alice_on_sibling_para,
				&local_alice
			));
		})
}

fn local_should_execute(instruction: Instruction<RuntimeCall>) -> Result<(), ProcessMessageError> {
	let weight = Weight::from_parts(1_000_000, 1000);
	let mut properties = Properties { weight_credit: weight, message_id: None };
	Barrier::should_execute::<RuntimeCall>(
		&Location::new(0, AccountId32 { network: None, id: ALICE }),
		&mut [instruction],
		weight,
		&mut properties,
	)
}

/// Wraps `instruction` in each nesting that `DenyRecursively` checks, including two levels deep.
fn with_nestings(instruction: Instruction<RuntimeCall>) -> [Instruction<RuntimeCall>; 5] {
	let nested = Xcm(vec![instruction.clone()]);
	[
		instruction,
		SetAppendix(nested.clone()),
		SetErrorHandler(nested.clone()),
		ExecuteWithOrigin { descendant_origin: None, xcm: nested.clone() },
		SetAppendix(Xcm(vec![SetErrorHandler(nested)])),
	]
}

fn initiate_transfer(
	destination: Location,
	remote_fees: Option<AssetTransferFilter>,
	assets: Vec<AssetTransferFilter>,
) -> Instruction<RuntimeCall> {
	InitiateTransfer {
		destination,
		remote_fees,
		preserve_origin: false,
		assets: assets.try_into().unwrap(),
		remote_xcm: Xcm(vec![]),
	}
}

#[test]
fn barrier_denies_relay_reserve_transfers_recursively() {
	let all = Wild(AllCounted(1));
	let reserve_transfers = [
		TransferReserveAsset {
			assets: (Parent, UNITS).into(),
			dest: Location::parent(),
			xcm: Xcm(vec![]),
		},
		DepositReserveAsset { assets: all.clone(), dest: Location::parent(), xcm: Xcm(vec![]) },
		InitiateReserveWithdraw {
			assets: all.clone(),
			reserve: Location::parent(),
			xcm: Xcm(vec![]),
		},
		initiate_transfer(
			Location::parent(),
			None,
			vec![AssetTransferFilter::ReserveDeposit(all.clone())],
		),
		initiate_transfer(
			Location::parent(),
			None,
			vec![
				AssetTransferFilter::Teleport(all.clone()),
				AssetTransferFilter::ReserveWithdraw(all.clone()),
			],
		),
		initiate_transfer(
			Location::parent(),
			Some(AssetTransferFilter::ReserveWithdraw(all.clone())),
			vec![AssetTransferFilter::Teleport(all.clone())],
		),
	];
	for instruction in reserve_transfers.into_iter().flat_map(with_nestings) {
		assert_eq!(
			local_should_execute(instruction.clone()),
			Err(ProcessMessageError::Unsupported),
			"{instruction:?}"
		);
	}

	let allowed = [
		ClearOrigin,
		initiate_transfer(
			Location::parent(),
			Some(AssetTransferFilter::Teleport(all.clone())),
			vec![AssetTransferFilter::Teleport(all.clone())],
		),
		initiate_transfer(
			Location::new(1, Parachain(2000)),
			Some(AssetTransferFilter::ReserveDeposit(all.clone())),
			vec![AssetTransferFilter::ReserveWithdraw(all)],
		),
	];
	for instruction in allowed.into_iter().flat_map(with_nestings) {
		assert_eq!(local_should_execute(instruction.clone()), Ok(()), "{instruction:?}");
	}
}

#[test]
fn governance_authorize_upgrade_works() {
	use paseo_runtime_constants::system_parachain::{ASSET_HUB_ID, COLLECTIVES_ID};

	// no - random non-system para
	assert_err!(
		parachains_runtimes_test_utils::test_cases::can_governance_authorize_upgrade::<
			Runtime,
			RuntimeOrigin,
		>(GovernanceOrigin::Location(Location::new(1, Parachain(12334)))),
		Either::Right(InstructionError { index: 0, error: XcmError::Barrier })
	);
	// no - random system para
	assert_err!(
		parachains_runtimes_test_utils::test_cases::can_governance_authorize_upgrade::<
			Runtime,
			RuntimeOrigin,
		>(GovernanceOrigin::Location(Location::new(1, Parachain(1765)))),
		Either::Right(InstructionError { index: 1, error: XcmError::BadOrigin })
	);
	// no - AssetHub
	assert_err!(
		parachains_runtimes_test_utils::test_cases::can_governance_authorize_upgrade::<
			Runtime,
			RuntimeOrigin,
		>(GovernanceOrigin::Location(Location::new(1, Parachain(ASSET_HUB_ID)))),
		Either::Right(InstructionError { index: 1, error: XcmError::BadOrigin })
	);
	// no - Collectives
	assert_err!(
		parachains_runtimes_test_utils::test_cases::can_governance_authorize_upgrade::<
			Runtime,
			RuntimeOrigin,
		>(GovernanceOrigin::Location(Location::new(1, Parachain(COLLECTIVES_ID)))),
		Either::Right(InstructionError { index: 1, error: XcmError::BadOrigin })
	);
	// no - Collectives Voice of Fellows plurality
	assert_err!(
		parachains_runtimes_test_utils::test_cases::can_governance_authorize_upgrade::<
			Runtime,
			RuntimeOrigin,
		>(GovernanceOrigin::LocationAndDescendOrigin(
			Location::new(1, Parachain(COLLECTIVES_ID)),
			Plurality { id: BodyId::Technical, part: BodyPart::Voice }.into()
		)),
		Either::Right(InstructionError { index: 2, error: XcmError::BadOrigin })
	);

	// ok - relaychain
	assert_ok!(parachains_runtimes_test_utils::test_cases::can_governance_authorize_upgrade::<
		Runtime,
		RuntimeOrigin,
	>(GovernanceOrigin::Location(RelayChainLocation::get())));
}

/// A Staking proxy can add/remove a StakingOperator proxy for the account it is proxying.
#[test]
fn staking_proxy_can_manage_staking_operator() {
	use asset_hub_paseo_runtime::{Proxy, ProxyType};
	use frame_support::traits::fungible::Mutate;
	use sp_runtime::traits::StaticLookup;

	ExtBuilder::<Runtime>::default()
		.with_collators(vec![AccountId::from(ALICE)])
		.with_session_keys(vec![(
			AccountId::from(ALICE),
			AccountId::from(ALICE),
			SessionKeys { aura: AuraId::from(sp_core::sr25519::Public::from_raw(ALICE)) },
		)])
		.build()
		.execute_with(|| {
			// Given: Alice, Bob, and Carol with sufficient balance
			let alice: AccountId = ALICE.into();
			let bob: AccountId = [2u8; 32].into();
			let carol: AccountId = [3u8; 32].into();

			Balances::mint_into(&alice, 100 * UNITS).unwrap();
			Balances::mint_into(&bob, 100 * UNITS).unwrap();
			Balances::mint_into(&carol, 100 * UNITS).unwrap();

			// Given: Alice has Bob as her Staking proxy
			assert_ok!(Proxy::add_proxy(
				RuntimeOrigin::signed(alice.clone()),
				<Runtime as frame_system::Config>::Lookup::unlookup(bob.clone()),
				ProxyType::Staking,
				0
			));

			// When: Bob (via proxy) adds Carol as StakingOperator for Alice
			let add_call = RuntimeCall::Proxy(pallet_proxy::Call::add_proxy {
				delegate: <Runtime as frame_system::Config>::Lookup::unlookup(carol.clone()),
				proxy_type: ProxyType::StakingOperator,
				delay: 0,
			});
			assert_ok!(Proxy::proxy(
				RuntimeOrigin::signed(bob.clone()),
				<Runtime as frame_system::Config>::Lookup::unlookup(alice.clone()),
				None,
				Box::new(add_call)
			));

			// Then: Carol is Alice's StakingOperator proxy
			let alice_proxies = pallet_proxy::Proxies::<Runtime>::get(&alice);
			assert!(
				alice_proxies
					.0
					.iter()
					.any(|p| p.delegate == carol && p.proxy_type == ProxyType::StakingOperator),
				"Carol should be Alice's StakingOperator proxy"
			);

			// When: Bob tries to add an Any proxy for Alice
			let add_any_call = RuntimeCall::Proxy(pallet_proxy::Call::add_proxy {
				delegate: <Runtime as frame_system::Config>::Lookup::unlookup(carol.clone()),
				proxy_type: ProxyType::Any,
				delay: 0,
			});
			// proxy() returns Ok(()) but inner call result is in ProxyExecuted event
			assert_ok!(Proxy::proxy(
				RuntimeOrigin::signed(bob.clone()),
				<Runtime as frame_system::Config>::Lookup::unlookup(alice.clone()),
				None,
				Box::new(add_any_call),
			));

			// Then: The ProxyExecuted event should contain CallFiltered error
			let events = frame_system::Pallet::<Runtime>::events();
			let proxy_executed = events.iter().rev().find_map(|record| {
				if let RuntimeEvent::Proxy(pallet_proxy::Event::ProxyExecuted { result }) =
					&record.event
				{
					Some(*result)
				} else {
					None
				}
			});
			assert_eq!(
				proxy_executed,
				Some(Err(frame_system::Error::<Runtime>::CallFiltered.into())),
				"Inner call should fail with CallFiltered"
			);

			// And: Carol was NOT added as Any proxy
			let alice_proxies = pallet_proxy::Proxies::<Runtime>::get(&alice);
			assert!(
				!alice_proxies
					.0
					.iter()
					.any(|p| p.delegate == carol && p.proxy_type == ProxyType::Any),
				"Carol should NOT be Alice's Any proxy - Staking proxy cannot add Any"
			);

			// When: Bob (via proxy) removes Carol as StakingOperator for Alice
			let remove_call = RuntimeCall::Proxy(pallet_proxy::Call::remove_proxy {
				delegate: <Runtime as frame_system::Config>::Lookup::unlookup(carol.clone()),
				proxy_type: ProxyType::StakingOperator,
				delay: 0,
			});
			assert_ok!(Proxy::proxy(
				RuntimeOrigin::signed(bob.clone()),
				<Runtime as frame_system::Config>::Lookup::unlookup(alice.clone()),
				None,
				Box::new(remove_call)
			));

			// Then: Carol is no longer Alice's StakingOperator proxy
			let alice_proxies = pallet_proxy::Proxies::<Runtime>::get(&alice);
			assert!(
				!alice_proxies
					.0
					.iter()
					.any(|p| p.delegate == carol && p.proxy_type == ProxyType::StakingOperator),
				"Carol should no longer be Alice's StakingOperator proxy"
			);
		});
}

/// Verifies StakingOperator filter allows validator operations and session key management,
/// but forbids fund management.
#[test]
fn staking_operator_filter_allows_validator_ops_and_session_keys() {
	use asset_hub_paseo_runtime::ProxyType;
	use frame_support::traits::InstanceFilter;
	use pallet_staking_async::{Call as StakingCall, RewardDestination, ValidatorPrefs};
	use pallet_staking_async_rc_client::Call as RcClientCall;

	let operator = ProxyType::StakingOperator;

	// StakingOperator can perform validator operations
	assert!(operator
		.filter(&RuntimeCall::Staking(StakingCall::validate { prefs: ValidatorPrefs::default() })));
	assert!(operator.filter(&RuntimeCall::Staking(StakingCall::chill {})));
	assert!(operator.filter(&RuntimeCall::Staking(StakingCall::kick { who: vec![] })));

	// StakingOperator can manage session keys
	assert!(operator.filter(&RuntimeCall::StakingRcClient(RcClientCall::set_keys {
		keys: Default::default(),
		proof: Default::default(),
		max_delivery_and_remote_execution_fee: None,
	})));
	assert!(operator.filter(&RuntimeCall::StakingRcClient(RcClientCall::purge_keys {
		max_delivery_and_remote_execution_fee: None,
	})));

	// StakingOperator can batch operations
	assert!(operator.filter(&RuntimeCall::Utility(pallet_utility::Call::batch { calls: vec![] })));
	assert!(
		operator.filter(&RuntimeCall::Utility(pallet_utility::Call::batch_all { calls: vec![] }))
	);
	assert!(
		operator.filter(&RuntimeCall::Utility(pallet_utility::Call::force_batch { calls: vec![] }))
	);

	// StakingOperator cannot use other utility calls
	assert!(!operator.filter(&RuntimeCall::Utility(pallet_utility::Call::as_derivative {
		index: 0,
		call: Box::new(RuntimeCall::System(frame_system::Call::remark { remark: vec![] })),
	})));
	assert!(!operator.filter(&RuntimeCall::Utility(pallet_utility::Call::dispatch_as {
		as_origin: Box::new(asset_hub_paseo_runtime::OriginCaller::system(
			frame_system::RawOrigin::Root,
		)),
		call: Box::new(RuntimeCall::System(frame_system::Call::remark { remark: vec![] })),
	})));
	assert!(!operator.filter(&RuntimeCall::Utility(pallet_utility::Call::with_weight {
		call: Box::new(RuntimeCall::System(frame_system::Call::remark { remark: vec![] })),
		weight: Default::default(),
	})));

	// StakingOperator cannot manage funds or nominations
	assert!(!operator.filter(&RuntimeCall::Staking(StakingCall::bond {
		value: 100,
		payee: RewardDestination::Staked
	})));
	assert!(!operator.filter(&RuntimeCall::Staking(StakingCall::unbond { value: 100 })));
	assert!(!operator.filter(&RuntimeCall::Staking(StakingCall::nominate { targets: vec![] })));
	assert!(!operator
		.filter(&RuntimeCall::Staking(StakingCall::update_payee { controller: [0u8; 32].into() })));
}

/// Test that a pure proxy stash can delegate to a StakingOperator
/// who can then call validate, chill, and manage session keys.
#[test]
fn pure_proxy_stash_can_delegate_to_staking_operator() {
	use asset_hub_paseo_runtime::ProxyType;

	let controller: AccountId = ALICE.into();
	let operator: AccountId = [2u8; 32].into();

	ExtBuilder::<Runtime>::default()
		.with_collators(vec![AccountId::from(ALICE)])
		.with_session_keys(vec![(
			AccountId::from(ALICE),
			AccountId::from(ALICE),
			SessionKeys { aura: AuraId::from(sp_core::sr25519::Public::from_raw(ALICE)) },
		)])
		.build()
		.execute_with(|| {
			use frame_support::traits::fungible::Mutate;

			// GIVEN: fund controller and operator
			assert_ok!(Balances::mint_into(&controller, 100 * UNITS));
			assert_ok!(Balances::mint_into(&operator, 100 * UNITS));

			// WHEN: controller creates a pure proxy stash with Staking proxy type
			assert_ok!(asset_hub_paseo_runtime::Proxy::create_pure(
				RuntimeOrigin::signed(controller.clone()),
				ProxyType::Staking,
				0,
				0
			));
			let pure_stash = asset_hub_paseo_runtime::Proxy::pure_account(
				&controller,
				&ProxyType::Staking,
				0,
				None,
			);

			// Fund the pure proxy stash
			assert_ok!(Balances::mint_into(&pure_stash, 100 * UNITS));

			// WHEN: controller (via Staking proxy) adds StakingOperator proxy for the operator
			let add_operator_call = RuntimeCall::Proxy(pallet_proxy::Call::add_proxy {
				delegate: operator.clone().into(),
				proxy_type: ProxyType::StakingOperator,
				delay: 0,
			});
			assert_ok!(asset_hub_paseo_runtime::Proxy::proxy(
				RuntimeOrigin::signed(controller.clone()),
				pure_stash.clone().into(),
				None,
				Box::new(add_operator_call),
			));

			// THEN: operator can call chill on behalf of pure proxy stash
			let chill_call = RuntimeCall::Staking(pallet_staking_async::Call::chill {});
			assert_ok!(asset_hub_paseo_runtime::Proxy::proxy(
				RuntimeOrigin::signed(operator.clone()),
				pure_stash.clone().into(),
				None,
				Box::new(chill_call),
			));

			// THEN: operator can call validate on behalf of pure proxy stash
			let validate_call = RuntimeCall::Staking(pallet_staking_async::Call::validate {
				prefs: Default::default(),
			});
			assert_ok!(asset_hub_paseo_runtime::Proxy::proxy(
				RuntimeOrigin::signed(operator.clone()),
				pure_stash.clone().into(),
				None,
				Box::new(validate_call),
			));

			// THEN: operator can call purge_keys (session key management on AssetHub)
			let purge_keys_call =
				RuntimeCall::StakingRcClient(pallet_staking_async_rc_client::Call::purge_keys {
					max_delivery_and_remote_execution_fee: None,
				});
			assert_ok!(asset_hub_paseo_runtime::Proxy::proxy(
				RuntimeOrigin::signed(operator.clone()),
				pure_stash.clone().into(),
				None,
				Box::new(purge_keys_call),
			));

			// THEN: operator CANNOT call bond (fund management is forbidden)
			let bond_call = RuntimeCall::Staking(pallet_staking_async::Call::bond {
				value: 10 * UNITS,
				payee: pallet_staking_async::RewardDestination::Staked,
			});
			assert_ok!(asset_hub_paseo_runtime::Proxy::proxy(
				RuntimeOrigin::signed(operator.clone()),
				pure_stash.clone().into(),
				None,
				Box::new(bond_call),
			));
			// Check that the proxied call failed due to filter (CallFiltered error)
			frame_system::Pallet::<Runtime>::assert_last_event(
				pallet_proxy::Event::ProxyExecuted {
					result: Err(frame_system::Error::<Runtime>::CallFiltered.into()),
				}
				.into(),
			);
		});
}

#[test]
fn slash_goes_to_dap_buffer_account() {
	use frame_support::traits::{
		fungible::{Balanced, Inspect},
		Hooks, OnUnbalanced,
	};
	use sp_runtime::BuildStorage;

	let dap_buffer = pallet_dap::Pallet::<Runtime>::buffer_account();
	let dap_staging = pallet_dap::Pallet::<Runtime>::staging_account();
	let ed = ExistentialDeposit::get();

	let mut t = frame_system::GenesisConfig::<Runtime>::default().build_storage().unwrap();
	pallet_balances::GenesisConfig::<Runtime> {
		balances: vec![
			(AccountId::from(ALICE), 1_000 * UNITS),
			(dap_buffer.clone(), ed),
			(dap_staging.clone(), ed),
		],
		..Default::default()
	}
	.assimilate_storage(&mut t)
	.unwrap();

	sp_io::TestExternalities::from(t).execute_with(|| {
		let dap_buffer_before = <Balances as Inspect<_>>::balance(&dap_buffer);
		let dap_staging_before = <Balances as Inspect<_>>::balance(&dap_staging);

		// When: a slash occurs (simulating staking slash via OnUnbalanced)
		let slash_amount = 100 * UNITS;
		let credit = <Balances as Balanced<AccountId>>::issue(slash_amount);
		Dap::on_unbalanced(credit);

		// Slash lands in staging first, not directly in the buffer.
		assert_eq!(
			<Balances as Inspect<_>>::balance(&dap_staging),
			dap_staging_before + slash_amount
		);
		assert_eq!(<Balances as Inspect<_>>::balance(&dap_buffer), dap_buffer_before);

		// on_idle drains staging into buffer and deactivates.
		<pallet_dap::Pallet<Runtime> as Hooks<_>>::on_idle(1, Weight::MAX);
		assert_eq!(<Balances as Inspect<_>>::balance(&dap_staging), dap_staging_before);
		assert_eq!(
			<Balances as Inspect<_>>::balance(&dap_buffer),
			dap_buffer_before + slash_amount
		);

		// When: another slash occurs
		let slash_amount_2 = 50 * UNITS;
		let credit2 = <Balances as Balanced<AccountId>>::issue(slash_amount_2);
		Dap::on_unbalanced(credit2);
		// Lands in staging again.
		assert_eq!(
			<Balances as Inspect<_>>::balance(&dap_staging),
			dap_staging_before + slash_amount_2
		);
		assert_eq!(
			<Balances as Inspect<_>>::balance(&dap_buffer),
			dap_buffer_before + slash_amount
		);

		// After on_idle: staging drains into buffer and deactivates.
		<pallet_dap::Pallet<Runtime> as Hooks<_>>::on_idle(2, Weight::MAX);
		assert_eq!(<Balances as Inspect<_>>::balance(&dap_staging), dap_staging_before);
		assert_eq!(
			<Balances as Inspect<_>>::balance(&dap_buffer),
			dap_buffer_before + slash_amount + slash_amount_2
		);
	});
}

#[test]
fn session_keys_are_compatible_between_ah_and_rc() {
	use asset_hub_paseo_runtime::staking::RelayChainSessionKeys;
	use sp_runtime::traits::OpaqueKeys;

	// Verify the key type IDs match in order.
	// This ensures that when keys are encoded on AssetHub and decoded on Paseo (or vice versa),
	// they map to the correct key types.
	assert_eq!(
		RelayChainSessionKeys::key_ids(),
		paseo_runtime::SessionKeys::key_ids(),
		"Session key type IDs must match between AssetHub and Paseo"
	);
}

/// Dust reaches the DAP instead of being burned, and is deactivated in the buffer.
#[test]
fn dust_goes_to_dap_and_is_deactivated() {
	use frame_support::traits::{
		fungible::{Inspect, Mutate},
		tokens::Preservation,
		Hooks,
	};
	use sp_runtime::BuildStorage;

	let dap_buffer = pallet_dap::Pallet::<Runtime>::buffer_account();
	let dap_staging = pallet_dap::Pallet::<Runtime>::staging_account();
	let ed = ExistentialDeposit::get();

	let mut t = frame_system::GenesisConfig::<Runtime>::default().build_storage().unwrap();
	pallet_balances::GenesisConfig::<Runtime> {
		balances: vec![
			(AccountId::from(ALICE), ed),
			(AccountId::from(BOB), ed),
			(dap_buffer.clone(), ed),
			(dap_staging.clone(), ed),
		],
		..Default::default()
	}
	.assimilate_storage(&mut t)
	.unwrap();

	sp_io::TestExternalities::from(t).execute_with(|| {
		let issuance_before = Balances::total_issuance();
		let inactive_before = Balances::inactive_issuance();
		let staging_before = <Balances as Inspect<_>>::balance(&dap_staging);
		let buffer_before = <Balances as Inspect<_>>::balance(&dap_buffer);

		// Reap Alice, leaving dust behind.
		let dust = ed / 2;
		assert_ok!(<Balances as Mutate<_>>::transfer(
			&AccountId::from(ALICE),
			&AccountId::from(BOB),
			ed - dust,
			Preservation::Expendable,
		));

		assert_eq!(<Balances as Inspect<_>>::balance(&AccountId::from(ALICE)), 0);
		assert_eq!(<Balances as Inspect<_>>::balance(&dap_staging), staging_before + dust);
		assert_eq!(Balances::total_issuance(), issuance_before);

		// The drain deactivates it: still issued, no longer active.
		<pallet_dap::Pallet<Runtime> as Hooks<_>>::on_idle(1, Weight::MAX);

		assert_eq!(<Balances as Inspect<_>>::balance(&dap_staging), staging_before);
		assert_eq!(<Balances as Inspect<_>>::balance(&dap_buffer), buffer_before + dust);
		assert_eq!(Balances::total_issuance(), issuance_before);
		assert_eq!(Balances::inactive_issuance(), inactive_before + dust);
	});
}

/// `Preserve` keeps staging at exactly its ED, so it is never reapable and the chain in
/// https://github.com/paritytech/polkadot-sdk/issues/12130 never starts.
#[test]
fn dap_staging_account_keeps_ed_through_drain() {
	use frame_support::traits::{
		fungible::{Inspect, Mutate},
		tokens::{DepositConsequence, Preservation, Provenance},
		Hooks,
	};
	use sp_runtime::BuildStorage;

	let dap_buffer = pallet_dap::Pallet::<Runtime>::buffer_account();
	let dap_staging = pallet_dap::Pallet::<Runtime>::staging_account();
	let ed = ExistentialDeposit::get();

	let mut t = frame_system::GenesisConfig::<Runtime>::default().build_storage().unwrap();
	pallet_balances::GenesisConfig::<Runtime> {
		balances: vec![
			(AccountId::from(ALICE), ed),
			(AccountId::from(BOB), ed),
			(dap_buffer.clone(), ed),
			(dap_staging.clone(), ed),
		],
		..Default::default()
	}
	.assimilate_storage(&mut t)
	.unwrap();

	sp_io::TestExternalities::from(t).execute_with(|| {
		// Draining an empty staging account leaves the ED.
		<pallet_dap::Pallet<Runtime> as Hooks<_>>::on_idle(1, Weight::MAX);
		assert_eq!(<Balances as Inspect<_>>::balance(&dap_staging), ed);

		// Dust arrives and drains in one pass, leaving the ED, not reaped.
		let dust = ed / 2;
		assert_ok!(<Balances as Mutate<_>>::transfer(
			&AccountId::from(ALICE),
			&AccountId::from(BOB),
			ed - dust,
			Preservation::Expendable,
		));
		assert_eq!(<Balances as Inspect<_>>::balance(&dap_staging), ed + dust);

		<pallet_dap::Pallet<Runtime> as Hooks<_>>::on_idle(2, Weight::MAX);
		assert_eq!(<Balances as Inspect<_>>::balance(&dap_staging), ed);
		assert!(frame_system::Pallet::<Runtime>::account_exists(&dap_staging));

		// Routed dust cannot bounce back out: a sub-ED deposit is refused.
		assert_eq!(
			<Balances as Inspect<_>>::can_deposit(
				&AccountId::from(ALICE),
				dust,
				Provenance::Extant
			),
			DepositConsequence::BelowMinimum
		);
	});
}

/// Even if that chain were to start, it stops after one call: the deposit back into the emptied
/// staging account fails `BelowMinimum`, so no fresh dust appears. Recursion would blow the stack.
#[test]
#[should_panic(expected = "Failed to deposit slash to DAP staging account")]
fn dust_removal_terminates_when_staging_is_dusted() {
	use frame_support::traits::{fungible::Mutate, tokens::Preservation};
	use sp_runtime::BuildStorage;

	let dap_staging = pallet_dap::Pallet::<Runtime>::staging_account();
	let ed = ExistentialDeposit::get();

	let mut t = frame_system::GenesisConfig::<Runtime>::default().build_storage().unwrap();
	pallet_balances::GenesisConfig::<Runtime> {
		balances: vec![(AccountId::from(BOB), ed), (dap_staging.clone(), ed)],
		..Default::default()
	}
	.assimilate_storage(&mut t)
	.unwrap();

	sp_io::TestExternalities::from(t).execute_with(|| {
		// Reap staging itself, so its dust routes back into it.
		let dust = ed / 2;
		let _ = <Balances as Mutate<_>>::transfer(
			&dap_staging,
			&AccountId::from(BOB),
			ed - dust,
			Preservation::Expendable,
		);
	});
}

/// Regression test for the dotUSD supply drift fixed by polkadot-fellows/runtimes#1334.
///
/// In `staging-xcm-executor` < 28.1.0 a failing `WithdrawAsset` rolled back the storage of the
/// assets already withdrawn by the same instruction, but dropped their credit only afterwards. The
/// credit drop decreased the asset's `supply` while the account balances stayed unchanged.
#[test]
fn failed_withdraw_asset_does_not_decrease_trust_backed_asset_supply() {
	use frame_support::traits::fungibles::{Inspect, Mutate};
	use xcm_executor::XcmExecutor;

	const DOT_USD: AssetIdForTrustBackedAssets = 7873;
	const AMOUNT: Balance = 1_000 * 1_000_000;

	ExtBuilder::<Runtime>::default().build().execute_with(|| {
		let alice = AccountId::from(ALICE);
		assert_ok!(Assets::force_create(
			RuntimeHelper::root_origin(),
			DOT_USD.into(),
			AccountId::from(SOME_ASSET_ADMIN).into(),
			true,
			1,
		));
		assert_ok!(Assets::mint_into(DOT_USD, &alice, AMOUNT));
		assert_eq!(Assets::total_issuance(DOT_USD), AMOUNT);

		let dot_usd = AssetIdForTrustBackedAssetsConvertLatest::convert_back(&DOT_USD).unwrap();
		// dotUSD sorts before DOT, so it is withdrawn first and the DOT withdrawal (Alice has
		// none) fails afterwards.
		let xcm = Xcm::<RuntimeCall>(vec![WithdrawAsset(
			vec![(dot_usd, AMOUNT).into(), (DotLocation::get(), UNITS).into()].into(),
		)]);

		let mut hash = xcm.using_encoded(sp_io::hashing::blake2_256);
		let outcome = XcmExecutor::<XcmConfig>::prepare_and_execute(
			Location::new(0, [AccountId32 { network: None, id: ALICE }]),
			xcm,
			&mut hash,
			Weight::MAX,
			Weight::MAX,
		);
		assert!(matches!(outcome, Outcome::Incomplete { .. }), "unexpected outcome: {outcome:?}");

		assert_eq!(Assets::balance(DOT_USD, &alice), AMOUNT);
		assert_eq!(Assets::total_issuance(DOT_USD), AMOUNT);
	});
}

mod pgas_fees {
	use asset_hub_paseo_runtime::{
		AllPalletsWithoutSystem, Assets, Balances, Executive, ExistentialDeposit, PgasAssetId,
		PgasMinBalance, Runtime, RuntimeCall, RuntimeEvent, SessionKeys, System,
		TransactionPayment, TxExtensionV1, UncheckedExtrinsic,
	};
	use codec::{Decode, Encode};
	use frame_support::{
		assert_ok,
		dispatch::GetDispatchInfo,
		traits::{
			fungible::Inspect as FungibleInspect,
			fungibles::{Inspect as FungiblesInspect, Mutate as FungiblesMutate},
			OnIdle,
		},
		weights::Weight,
	};
	use parachains_common::{AccountId, AuraId};
	use paseo_runtime_constants::system_parachain::ASSET_HUB_ID;
	use polkadot_runtime_common::claims as pallet_claims;
	use sp_keyring::Sr25519Keyring;
	use sp_runtime::{
		generic,
		transaction_validity::{InvalidTransaction, TransactionValidityError},
	};
	use xcm::latest::Location;

	use asset_test_utils::ExtBuilder;

	use super::{assert_asset_fee_goes_to_staking_pot, sign_v1, ALICE};

	/// Builds a V1 general extrinsic whose `ChargePGAS` has the PGAS path enabled. The
	/// `legacy_v0` module's helper cannot be reused: it intentionally creates a legacy V0 signed
	/// transaction with ordinary asset payment rather than a V1 `ChargePGAS` transaction.
	fn construct_extrinsic(sender: Sr25519Keyring, call: RuntimeCall) -> UncheckedExtrinsic {
		construct_extrinsic_with_payment(sender, call, 0, None)
	}

	fn construct_extrinsic_with_tip(
		sender: Sr25519Keyring,
		call: RuntimeCall,
		tip: u128,
	) -> UncheckedExtrinsic {
		construct_extrinsic_with_payment(sender, call, tip, None)
	}

	/// Builds the V1 extrinsic. `ChargeAssetTxPayment` pays in `asset_id`, or natively for `None`,
	/// when `ChargePGAS` does not take the fee in PGAS.
	fn construct_extrinsic_with_payment(
		sender: Sr25519Keyring,
		call: RuntimeCall,
		tip: u128,
		asset_id: Option<Location>,
	) -> UncheckedExtrinsic {
		let account_id = AccountId::from(sender.public());
		let nonce = frame_system::Pallet::<Runtime>::account(&account_id).nonce;
		sign_v1(
			sender,
			call,
			TxExtensionV1::from((
				(
					(),
					pallet_verify_signature::VerifySignature::<Runtime>::Disabled,
					indiv_pallet_scarcity::extension::AsScarcity::<Runtime>::new(None),
					frame_system::AuthorizeCall::<Runtime>::new(),
					indiv_pallet_pgas::AsPgas::<Runtime>::new(None),
					indiv_pallet_dotns_gateway::AsDotnsGateway::<Runtime>::new(None),
				),
				indiv_pallet_origin_restriction::RestrictOrigin::<Runtime>::new(true),
				frame_system::CheckNonZeroSender::<Runtime>::new(),
				frame_system::CheckSpecVersion::<Runtime>::new(),
				frame_system::CheckTxVersion::<Runtime>::new(),
				frame_system::CheckGenesis::<Runtime>::new(),
				frame_system::CheckEra::<Runtime>::from(generic::Era::Immortal),
				frame_system::CheckNonce::<Runtime>::from(nonce),
				frame_system::CheckWeight::<Runtime>::new(),
				pallet_pgas_allowance::ChargePGAS::<
					Runtime,
					pallet_asset_conversion_tx_payment::ChargeAssetTxPayment<Runtime>,
				>::from(
					pallet_asset_conversion_tx_payment::ChargeAssetTxPayment::<Runtime>::from(
						tip, asset_id,
					),
				),
				pallet_claims::PrevalidateAttests::<Runtime>::new(),
				(
					frame_metadata_hash_extension::CheckMetadataHash::<Runtime>::new(false),
					pallet_revive::evm::tx_extension::SetOrigin::<Runtime>::default(),
				),
			)),
		)
	}

	#[test]
	fn general_v1_signature_is_encoded_and_rejects_call_tampering_and_replay() {
		let alice = AccountId::from(ALICE);
		let bob = AccountId::from(Sr25519Keyring::Bob.public());
		let endowment = 100 * ExistentialDeposit::get();

		ExtBuilder::<Runtime>::default()
			.with_collators(vec![alice.clone()])
			.with_session_keys(vec![(
				alice.clone(),
				alice,
				SessionKeys { aura: AuraId::from(sp_core::sr25519::Public::from_raw(ALICE)) },
			)])
			.with_balances(vec![
				(bob.clone(), endowment),
				(pallet_dap::Pallet::<Runtime>::staging_account(), ExistentialDeposit::get()),
			])
			.with_para_id(ASSET_HUB_ID.into())
			.build()
			.execute_with(|| {
				let call = RuntimeCall::System(frame_system::Call::remark_with_event {
					remark: b"original".to_vec(),
				});
				let encoded = construct_extrinsic(Sr25519Keyring::Bob, call).encode();
				let decoded = UncheckedExtrinsic::decode(&mut &encoded[..])
					.expect("a V1 general transaction decodes using the real runtime type");
				assert!(matches!(
					decoded.0.preamble,
					generic::Preamble::General(sp_runtime::traits::ExtensionVariant::Other(_))
				));

				let mut tampered = decoded.clone();
				tampered.0.function = RuntimeCall::System(frame_system::Call::remark_with_event {
					remark: b"tampered".to_vec(),
				});
				tampered.0.encoded_call = None;
				assert_eq!(
					Executive::apply_extrinsic(tampered),
					Err(TransactionValidityError::Invalid(InvalidTransaction::BadProof)),
					"VerifySignature must cover the V1 call"
				);

				assert_ok!(Executive::apply_extrinsic(decoded.clone()).unwrap());
				assert_eq!(frame_system::Pallet::<Runtime>::account_nonce(&bob), 1);
				assert_eq!(
					Executive::apply_extrinsic(decoded),
					Err(TransactionValidityError::Invalid(InvalidTransaction::Stale)),
					"a consumed V1 transaction must fail nonce validation when replayed"
				);
			});
	}

	#[test]
	fn general_v1_signature_allows_the_payment_tip_it_signed() {
		let alice = AccountId::from(ALICE);
		let bob = AccountId::from(Sr25519Keyring::Bob.public());
		let endowment = 100 * ExistentialDeposit::get();

		ExtBuilder::<Runtime>::default()
			.with_collators(vec![alice.clone()])
			.with_session_keys(vec![(
				alice.clone(),
				alice,
				SessionKeys { aura: AuraId::from(sp_core::sr25519::Public::from_raw(ALICE)) },
			)])
			.with_balances(vec![
				(bob.clone(), endowment),
				(pallet_dap::Pallet::<Runtime>::staging_account(), ExistentialDeposit::get()),
			])
			.with_para_id(ASSET_HUB_ID.into())
			.build()
			.execute_with(|| {
				let call = RuntimeCall::System(frame_system::Call::remark_with_event {
					remark: b"signed payment tip".to_vec(),
				});
				let tip = ExistentialDeposit::get();

				let untipped = construct_extrinsic_with_tip(Sr25519Keyring::Bob, call.clone(), 0);
				let before = <Balances as FungibleInspect<AccountId>>::balance(&bob);
				let untipped_len = untipped.encode().len();
				assert_ok!(Executive::apply_extrinsic(untipped).unwrap());
				let untipped_cost =
					before - <Balances as FungibleInspect<AccountId>>::balance(&bob);

				// A larger tip encodes to more bytes, so the length fee grows with it.
				let tipped = construct_extrinsic_with_tip(Sr25519Keyring::Bob, call, tip);
				let length_fee_delta = TransactionPayment::length_to_fee(
					(tipped.encode().len() - untipped_len) as u32,
				);
				let before = <Balances as FungibleInspect<AccountId>>::balance(&bob);
				assert_ok!(Executive::apply_extrinsic(tipped).unwrap());
				assert_eq!(
					before - <Balances as FungibleInspect<AccountId>>::balance(&bob),
					untipped_cost + tip + length_fee_delta,
					"the tip the V1 signature covers is charged on top of the fee"
				);
			});
	}

	/// PGAS pays the fee of any call. A signer holding nothing but PGAS pays for both a Revive
	/// call and a `remark` in PGAS; a signer one planck short of the fee in PGAS is refused.
	#[test]
	fn pgas_pays_the_fee_of_any_call() {
		let alice = AccountId::from(ALICE);
		let bob = AccountId::from(Sr25519Keyring::Bob.public());
		let charlie = AccountId::from(Sr25519Keyring::Charlie.public());

		ExtBuilder::<Runtime>::default()
			.with_collators(vec![alice.clone()])
			.with_session_keys(vec![(
				alice.clone(),
				alice.clone(),
				SessionKeys { aura: AuraId::from(sp_core::sr25519::Public::from_raw(ALICE)) },
			)])
			.with_para_id(ASSET_HUB_ID.into())
			.build()
			.execute_with(|| {
				assert_ok!(indiv_pallet_pgas::Pallet::<Runtime>::do_create_pgas_asset());
				let pgas = PgasAssetId::get();
				let endowment = 100 * ExistentialDeposit::get();
				assert_ok!(<Assets as FungiblesMutate<AccountId>>::mint_into(
					pgas, &bob, endowment
				));

				let revive_call = RuntimeCall::Revive(pallet_revive::Call::map_account {});
				let remark = RuntimeCall::System(frame_system::Call::remark { remark: vec![] });
				let xt_bob_revive = construct_extrinsic(Sr25519Keyring::Bob, revive_call.clone());
				let xt_charlie = construct_extrinsic(Sr25519Keyring::Charlie, revive_call);

				assert_eq!(<Balances as FungibleInspect<AccountId>>::balance(&bob), 0);
				assert_eq!(<Balances as FungibleInspect<AccountId>>::balance(&charlie), 0);
				assert!(!frame_system::Pallet::<Runtime>::account_exists(&charlie));

				// Endow Charlie one planck short of the fee. The balance keeps his account alive
				let fee = pallet_transaction_payment::Pallet::<Runtime>::compute_fee(
					xt_charlie.encoded_size() as u32,
					&xt_charlie.get_dispatch_info(),
					0,
				);
				let charlie_endowment = fee - 1;
				assert!(
					charlie_endowment >= PgasMinBalance::get(),
					"the PGAS endowment must be holdable yet insufficient for the fee"
				);
				assert_ok!(<Assets as FungiblesMutate<AccountId>>::mint_into(
					pgas,
					&charlie,
					charlie_endowment
				));
				assert!(frame_system::Pallet::<Runtime>::account_exists(&charlie));

				// A Revive call is fee-payable in PGAS whatever its dispatch outcome.
				assert!(Executive::apply_extrinsic(xt_bob_revive).is_ok());

				let paid = endowment - <Assets as FungiblesInspect<AccountId>>::balance(pgas, &bob);
				assert!(paid > 0, "the fee should have been taken in PGAS");
				assert_eq!(<Balances as FungibleInspect<AccountId>>::balance(&bob), 0);
				assert!(
					System::events().iter().any(|record| matches!(
						record.event,
						RuntimeEvent::PgasAllowance(
							pallet_pgas_allowance::Event::PGASFeePaid { actual_fee, .. }
						) if actual_fee == paid
					)),
					"a PGASFeePaid event should report the fee burned"
				);

				// A non-Revive call takes the PGAS path too.
				System::reset_events();
				let xt_bob_remark = construct_extrinsic(Sr25519Keyring::Bob, remark);
				let pgas_left = <Assets as FungiblesInspect<AccountId>>::balance(pgas, &bob);
				assert!(Executive::apply_extrinsic(xt_bob_remark).is_ok());

				let paid = pgas_left - <Assets as FungiblesInspect<AccountId>>::balance(pgas, &bob);
				assert!(paid > 0, "the remark fee should have been taken in PGAS");
				assert_eq!(<Balances as FungibleInspect<AccountId>>::balance(&bob), 0);
				assert!(
					System::events().iter().any(|record| matches!(
						record.event,
						RuntimeEvent::PgasAllowance(
							pallet_pgas_allowance::Event::PGASFeePaid { actual_fee, .. }
						) if actual_fee == paid
					)),
					"a PGASFeePaid event should report the remark fee burned"
				);

				assert_eq!(
					Executive::apply_extrinsic(xt_charlie),
					Err(TransactionValidityError::Invalid(InvalidTransaction::Payment))
				);
				assert_eq!(
					<Assets as FungiblesInspect<AccountId>>::balance(pgas, &charlie),
					charlie_endowment,
					"a rejected transaction does not touch the signer's PGAS"
				);
			});
	}

	/// A signer whose PGAS balance does not cover the fee pays it in the native asset instead.
	#[test]
	fn dot_pays_the_fee_when_pgas_is_insufficient() {
		let alice = AccountId::from(ALICE);
		let bob = AccountId::from(Sr25519Keyring::Bob.public());
		let endowment = 100 * ExistentialDeposit::get();

		ExtBuilder::<Runtime>::default()
			.with_collators(vec![alice.clone()])
			.with_session_keys(vec![(
				alice.clone(),
				alice.clone(),
				SessionKeys { aura: AuraId::from(sp_core::sr25519::Public::from_raw(ALICE)) },
			)])
			.with_balances(vec![
				(bob.clone(), endowment),
				(pallet_dap::Pallet::<Runtime>::staging_account(), ExistentialDeposit::get()),
			])
			.with_para_id(ASSET_HUB_ID.into())
			.build()
			.execute_with(|| {
				assert_ok!(indiv_pallet_pgas::Pallet::<Runtime>::do_create_pgas_asset());
				let pgas = PgasAssetId::get();

				let call = RuntimeCall::Revive(pallet_revive::Call::map_account {});
				let xt = construct_extrinsic(Sr25519Keyring::Bob, call);

				let info = xt.get_dispatch_info();
				let fee = pallet_transaction_payment::Pallet::<Runtime>::compute_fee(
					xt.encoded_size() as u32,
					&info,
					0,
				);
				let pgas_endowment = fee - 1;
				assert!(
					pgas_endowment >= PgasMinBalance::get(),
					"the PGAS endowment must be holdable yet insufficient for the fee"
				);
				assert_ok!(<Assets as FungiblesMutate<AccountId>>::mint_into(
					pgas,
					&bob,
					pgas_endowment
				));

				assert!(Executive::apply_extrinsic(xt).is_ok());

				let paid = endowment - <Balances as FungibleInspect<AccountId>>::balance(&bob);
				assert!(paid > 0, "the fee should have been taken from the native balance");
				assert_eq!(
					<Assets as FungiblesInspect<AccountId>>::balance(pgas, &bob),
					pgas_endowment,
					"the insufficient PGAS balance should be left untouched"
				);
				assert!(
					System::events().iter().any(|record| matches!(
						record.event,
						RuntimeEvent::TransactionPayment(
							pallet_transaction_payment::Event::TransactionFeePaid {
								actual_fee, ..
							}
						) if actual_fee == paid
					)),
					"a TransactionFeePaid event should report the native fee"
				);
				assert!(
					!System::events().iter().any(|record| matches!(
						record.event,
						RuntimeEvent::PgasAllowance(
							pallet_pgas_allowance::Event::PGASFeePaid { .. }
						)
					)),
					"no fee should have been taken in PGAS"
				);
			});
	}

	/// A native fee that a V1 transaction pays goes to the DAP buffer, as with V0.
	#[test]
	fn native_fee_goes_to_dap_buffer() {
		let alice = AccountId::from(ALICE);
		let bob = AccountId::from(Sr25519Keyring::Bob.public());
		let buffer = pallet_dap::Pallet::<Runtime>::buffer_account();
		let staging = pallet_dap::Pallet::<Runtime>::staging_account();
		let ed = ExistentialDeposit::get();

		// `on_idle` drains staging with `Preservation::Preserve`, so staging holds ED.
		ExtBuilder::<Runtime>::default()
			.with_collators(vec![alice.clone()])
			.with_session_keys(vec![(
				alice.clone(),
				alice,
				SessionKeys { aura: AuraId::from(sp_core::sr25519::Public::from_raw(ALICE)) },
			)])
			.with_balances(vec![(bob.clone(), 100 * ed), (buffer.clone(), ed), (staging, ed)])
			.with_para_id(ASSET_HUB_ID.into())
			.build()
			.execute_with(|| {
				let bob_before = <Balances as FungibleInspect<AccountId>>::balance(&bob);
				let buffer_before = <Balances as FungibleInspect<AccountId>>::balance(&buffer);
				let issuance_before = <Balances as FungibleInspect<AccountId>>::total_issuance();

				let call = RuntimeCall::System(frame_system::Call::remark { remark: vec![] });
				let xt = construct_extrinsic(Sr25519Keyring::Bob, call);
				assert_ok!(Executive::apply_extrinsic(xt).unwrap());

				let paid = bob_before - <Balances as FungibleInspect<AccountId>>::balance(&bob);
				assert!(paid > 0, "the fee should have been taken from the native balance");

				<AllPalletsWithoutSystem as OnIdle<_>>::on_idle(
					System::block_number(),
					Weight::MAX,
				);

				assert_eq!(
					<Balances as FungibleInspect<AccountId>>::balance(&buffer),
					buffer_before + paid
				);
				assert_eq!(
					<Balances as FungibleInspect<AccountId>>::total_issuance(),
					issuance_before
				);
			});
	}

	#[test]
	fn asset_fee_goes_to_staking_pot() {
		assert_asset_fee_goes_to_staking_pot(|sender, call, asset_id| {
			construct_extrinsic_with_payment(sender, call, 0, Some(asset_id))
		});
	}
}

mod external_asset_teleport {
	// The trusted-reserve teleporter reads `ParachainInfo`, so every check runs inside
	// externalities.
	use super::*;
	use paseo_runtime_constants::system_parachain::PEOPLE_ID;

	type IsTeleporter = <XcmConfig as xcm_executor::Config>::IsTeleporter;

	fn people_origin() -> Location {
		Location::new(1, [Parachain(PEOPLE_ID)])
	}

	fn external_asset(amount: u128) -> Asset {
		(ExternalAssetLocation::get(), amount).into()
	}

	#[test]
	fn external_asset_teleport_from_people_is_accepted() {
		sp_io::TestExternalities::default().execute_with(|| {
			assert!(IsTeleporter::contains(&external_asset(1_000), &people_origin()));
		});
	}

	#[test]
	fn external_asset_teleport_from_relay_is_rejected() {
		sp_io::TestExternalities::default().execute_with(|| {
			assert!(!IsTeleporter::contains(&external_asset(1_000), &Location::parent()));
		});
	}

	#[test]
	fn external_asset_teleport_from_random_sibling_is_rejected() {
		sp_io::TestExternalities::default().execute_with(|| {
			let random_sibling = Location::new(1, [Parachain(4242)]);
			assert!(!IsTeleporter::contains(&external_asset(1_000), &random_sibling));
		});
	}

	#[test]
	fn wrong_asset_teleport_from_people_is_rejected() {
		sp_io::TestExternalities::default().execute_with(|| {
			// Different GeneralIndex (not the external asset).
			let wrong_asset: Asset = (
				Location::new(
					0,
					[PalletInstance(50), GeneralIndex((EXTERNAL_ASSET_ID + 1) as u128)],
				),
				1_000u128,
			)
				.into();
			assert!(!IsTeleporter::contains(&wrong_asset, &people_origin()));
		});
	}

	#[test]
	fn wrong_pallet_index_teleport_from_people_is_rejected() {
		sp_io::TestExternalities::default().execute_with(|| {
			// Right asset id, wrong pallet instance.
			let wrong_asset: Asset = (
				Location::new(0, [PalletInstance(99), GeneralIndex(EXTERNAL_ASSET_ID as u128)]),
				1_000u128,
			)
				.into();
			assert!(!IsTeleporter::contains(&wrong_asset, &people_origin()));
		});
	}

	#[test]
	fn dot_teleport_from_relay_still_works() {
		sp_io::TestExternalities::default().execute_with(|| {
			// Regression: pre-existing native-asset teleport rules unaffected.
			let dot: Asset = (DotLocation::get(), 1_000u128).into();
			assert!(IsTeleporter::contains(&dot, &Location::parent()));
		});
	}
}

/// The transaction pipeline is what decides whether a call can reach dispatch unpaid, so its shape
/// is an invariant of this chain, not an implementation detail.
mod tx_extension_pipeline {
	use asset_hub_paseo_runtime::{Runtime, RuntimeCall, TxExtensionV0, TxExtensionV1};
	use asset_test_utils::ExtBuilder;
	use codec::Decode;
	use sp_runtime::traits::TransactionExtension;

	/// The frozen standard pipeline that signed (V4) and Ethereum transactions use, in the order
	/// it runs. It is the fellowship Asset Hub pipeline.
	const V0_PIPELINE: [&str; 13] = [
		"AuthorizeCall",
		"CheckNonZeroSender",
		"CheckSpecVersion",
		"CheckTxVersion",
		"CheckGenesis",
		"CheckMortality",
		"CheckNonce",
		"CheckWeight",
		"ChargeAssetTxPayment",
		"PrevalidateAttests",
		"CheckMetadataHash",
		"EthSetOrigin",
		"StorageWeightReclaim",
	];

	/// Every extension of the V1 pipeline, in the order it runs.
	///
	/// The five ahead of `RestrictOrigins` are the ones that replace the origin, and everything
	/// that charges the transaction runs after it. An extension that installs an origin the
	/// payment extensions do not charge therefore needs an allowance in
	/// `pallet-origin-restriction` to bound it, which is why an addition anywhere in this list is
	/// a deliberate change rather than an implementation detail.
	const V1_PIPELINE: [&str; 19] = [
		"UnitTransactionExtension",
		"VerifyMultiSignature",
		"AsScarcity",
		"AuthorizeCall",
		"AsPgas",
		"AsDotnsGateway",
		"RestrictOrigins",
		"CheckNonZeroSender",
		"CheckSpecVersion",
		"CheckTxVersion",
		"CheckGenesis",
		"CheckMortality",
		"CheckNonce",
		"CheckWeight",
		"ChargeAssetTxPayment",
		"PrevalidateAttests",
		"CheckMetadataHash",
		"EthSetOrigin",
		"StorageWeightReclaim",
	];

	#[test]
	fn the_pipeline_is_the_expected_one() {
		let v0 = <TxExtensionV0 as TransactionExtension<RuntimeCall>>::metadata()
			.into_iter()
			.map(|meta| meta.identifier)
			.collect::<Vec<_>>();
		assert_eq!(v0, V0_PIPELINE);

		let identifiers = <TxExtensionV1 as TransactionExtension<RuntimeCall>>::metadata()
			.into_iter()
			.map(|meta| meta.identifier)
			.collect::<Vec<_>>();

		assert_eq!(identifiers, V1_PIPELINE);
	}

	#[test]
	fn runtime_metadata_advertises_the_frozen_v0_and_individuality_v1_pipelines() {
		ExtBuilder::<Runtime>::default().build().execute_with(|| {
			let v15 = Runtime::metadata_at_version(15).expect("V15 metadata is supported");
			let v15 = frame_metadata::RuntimeMetadataPrefixed::decode(&mut &v15[..])
				.expect("the runtime API returns decodable V15 metadata");
			let frame_metadata::RuntimeMetadata::V15(v15) = v15.1 else {
				panic!("metadata_at_version(15) must return V15 metadata")
			};
			let v15_identifiers = v15
				.extrinsic
				.signed_extensions
				.iter()
				.map(|extension| extension.identifier.as_str())
				.collect::<Vec<_>>();
			assert_eq!(v15_identifiers, V0_PIPELINE);

			let v16 = Runtime::metadata_at_version(16).expect("V16 metadata is supported");
			let v16 = frame_metadata::RuntimeMetadataPrefixed::decode(&mut &v16[..])
				.expect("the runtime API returns decodable V16 metadata");
			let frame_metadata::RuntimeMetadata::V16(v16) = v16.1 else {
				panic!("metadata_at_version(16) must return V16 metadata")
			};
			let pipelines = v16
				.extrinsic
				.transaction_extensions_by_version
				.iter()
				.map(|(version, references)| {
					let identifiers = references
						.iter()
						.map(|codec::Compact(index)| {
							v16.extrinsic.transaction_extensions[*index as usize]
								.identifier
								.as_str()
						})
						.collect::<Vec<_>>();
					(*version, identifiers)
				})
				.collect::<Vec<_>>();
			assert_eq!(pipelines, vec![(0, V0_PIPELINE.to_vec()), (1, V1_PIPELINE.to_vec())]);
		});
	}
}

/// Runtime-created members-subscriber retries select V0 and keep call authorization.
mod authorized_ocw {
	use asset_hub_paseo_runtime::{Executive, Runtime, RuntimeCall, UncheckedExtrinsic};
	use asset_test_utils::ExtBuilder;
	use codec::{Decode, Encode};
	use frame_support::assert_ok;
	use frame_system::offchain::CreateAuthorizedTransaction;
	use indiv_pallet_members_subscriber::{
		types::{RingCollectionState, SubscriptionStatus},
		RingCollectionStates, Subscription,
	};
	use sp_runtime::{
		generic,
		traits::ExtensionVariant,
		transaction_validity::{InvalidTransaction, TransactionValidityError},
		BoundedVec,
	};

	fn due_replay_missing_roots_call() -> RuntimeCall {
		let identifier = *indiv_pallet_alias_accounts::PEOPLE_IDENTIFIER;
		RuntimeCall::MembersSubscriber(
			indiv_pallet_members_subscriber::Call::replay_missing_roots {
				identifier,
				indices: BoundedVec::try_from(vec![0])
					.expect("one index is within the runtime bound"),
				discriminator: 0,
			},
		)
	}

	fn set_due_replay_missing_root() {
		let identifier = *indiv_pallet_alias_accounts::PEOPLE_IDENTIFIER;
		let mut state = RingCollectionState::default();
		state
			.missing_indices
			.try_insert(0, 0)
			.expect("one missing root is within the runtime bound");
		RingCollectionStates::<Runtime>::insert(identifier, state);
		Subscription::<Runtime>::put(SubscriptionStatus::Active { initialized_at_sequence: 0 });
		pallet_timestamp::Now::<Runtime>::put(61_000u64);
	}

	fn missing_root_attempts() -> Option<u32> {
		let identifier = *indiv_pallet_alias_accounts::PEOPLE_IDENTIFIER;
		RingCollectionStates::<Runtime>::get(identifier)
			.missing_indices
			.get(&0)
			.copied()
	}

	fn ocw_transaction(call: RuntimeCall) -> UncheckedExtrinsic {
		let encoded =
			<Runtime as CreateAuthorizedTransaction<RuntimeCall>>::create_authorized_transaction(
				call,
			)
			.encode();
		UncheckedExtrinsic::decode(&mut &encoded[..])
			.expect("the runtime-created authorized transaction decodes")
	}

	#[test]
	fn due_authorized_replay_selects_v0_and_dispatches_only_while_due() {
		ExtBuilder::<Runtime>::default().build().execute_with(|| {
			let identifier = *indiv_pallet_alias_accounts::PEOPLE_IDENTIFIER;
			set_due_replay_missing_root();
			let xt = ocw_transaction(due_replay_missing_roots_call());
			assert!(
				matches!(xt.0.preamble, generic::Preamble::General(ExtensionVariant::V0(_))),
				"the authorized OCW transaction must select V0"
			);

			assert_ok!(Executive::apply_extrinsic(xt).unwrap());
			assert_eq!(
				missing_root_attempts(),
				Some(1),
				"the due authorized call dispatches and records its replay attempt"
			);

			// Model receipt of the root and move past the cooldown. The retry must fail
			// because this root is no longer missing.
			RingCollectionStates::<Runtime>::mutate(identifier, |state| {
				state.missing_indices.remove(&0);
			});
			pallet_timestamp::Now::<Runtime>::put(1_000_000u64);
			assert_eq!(
				Executive::apply_extrinsic(ocw_transaction(due_replay_missing_roots_call()))
					.unwrap_err(),
				TransactionValidityError::Invalid(InvalidTransaction::Stale),
				"AuthorizeCall must not bypass the replay preconditions"
			);
		});
	}
}

/// Legacy V4 signed transactions and Ethereum transactions run through the frozen V0 pipeline.
mod legacy_v0 {
	use asset_hub_paseo_runtime::{
		Balances, Executive, ExistentialDeposit, Revive, Runtime, RuntimeCall, SessionKeys, System,
		TxExtensionV0, UncheckedExtrinsic,
	};
	use asset_test_utils::ExtBuilder;
	use codec::{Decode, Encode};
	use frame_support::{
		assert_ok,
		traits::{fungible::Inspect, Get, SignedTransactionBuilder},
	};
	use pallet_revive::{
		evm::{Account as EthereumAccount, GenericTransaction},
		RUNTIME_PALLETS_ADDR,
	};
	use parachains_common::{AccountId, AuraId};
	use paseo_runtime_constants::system_parachain::ASSET_HUB_ID;
	use polkadot_runtime_common::claims as pallet_claims;
	use sp_core::U256;
	use sp_keyring::Sr25519Keyring;
	use sp_runtime::{generic, MultiSignature};
	use xcm::latest::Location;

	use super::{assert_asset_fee_goes_to_staking_pot, ALICE};

	/// Builds a V0 signed extrinsic that pays its fee in `asset_id`, or natively for `None`.
	fn construct_extrinsic_paying_in(
		sender: Sr25519Keyring,
		call: RuntimeCall,
		asset_id: Option<Location>,
	) -> UncheckedExtrinsic {
		let account_id = AccountId::from(sender.public());
		let nonce = frame_system::Pallet::<Runtime>::account(&account_id).nonce;
		let tx_ext = TxExtensionV0::from((
			frame_system::AuthorizeCall::<Runtime>::new(),
			frame_system::CheckNonZeroSender::<Runtime>::new(),
			frame_system::CheckSpecVersion::<Runtime>::new(),
			frame_system::CheckTxVersion::<Runtime>::new(),
			frame_system::CheckGenesis::<Runtime>::new(),
			frame_system::CheckEra::<Runtime>::from(generic::Era::Immortal),
			frame_system::CheckNonce::<Runtime>::from(nonce),
			frame_system::CheckWeight::<Runtime>::new(),
			pallet_asset_conversion_tx_payment::ChargeAssetTxPayment::<Runtime>::from(0, asset_id),
			pallet_claims::PrevalidateAttests::<Runtime>::new(),
			frame_metadata_hash_extension::CheckMetadataHash::<Runtime>::new(false),
			pallet_revive::evm::tx_extension::SetOrigin::<Runtime>::default(),
		));
		let payload =
			sp_runtime::generic::SignedPayload::new(call.clone(), tx_ext.clone()).unwrap();
		let signature = payload.using_encoded(|e| sender.sign(e));
		UncheckedExtrinsic::new_signed_transaction(
			call,
			account_id.into(),
			MultiSignature::Sr25519(signature),
			tx_ext,
		)
	}

	#[test]
	fn signed_ethereum_transaction_executes_and_charges_the_recovered_account() {
		let ethereum = EthereumAccount::default();
		let account = ethereum.substrate_account();
		let buffer = pallet_dap::Pallet::<Runtime>::buffer_account();
		let staging = pallet_dap::Pallet::<Runtime>::staging_account();
		let ed = ExistentialDeposit::get();

		ExtBuilder::<Runtime>::default()
			.with_collators(vec![AccountId::from(ALICE)])
			.with_session_keys(vec![(
				AccountId::from(ALICE),
				AccountId::from(ALICE),
				SessionKeys { aura: AuraId::from(sp_core::sr25519::Public::from_raw(ALICE)) },
			)])
			.with_balances(vec![
				(AccountId::from(ALICE), 100 * ed),
				(account.clone(), 100 * ed),
				(buffer, ed),
				(staging, ed),
			])
			.with_para_id(ASSET_HUB_ID.into())
			.build()
			.execute_with(|| {
				let nonce_before = System::account_nonce(&account);
				let remark = RuntimeCall::System(frame_system::Call::remark {
					remark: b"signed ethereum transaction".to_vec(),
				});
				let mut transaction = GenericTransaction {
					from: Some(ethereum.address()),
					chain_id: Some(U256::from(
						<<Runtime as pallet_revive::Config>::ChainId as Get<u64>>::get(),
					)),
					nonce: Some(nonce_before.into()),
					to: Some(RUNTIME_PALLETS_ADDR),
					input: remark.encode().into(),
					..Default::default()
				};
				let dry_run = frame_support::storage::with_transaction(|| {
					frame_support::storage::TransactionOutcome::Rollback(Ok::<
						_,
						sp_runtime::DispatchError,
					>(
						Revive::dry_run_eth_transact(transaction.clone(), None, true, None),
					))
				})
				.expect("rolling back the estimate succeeds")
				.expect("the runtime pallet call can be estimated");
				transaction.gas = Some(dry_run.eth_gas);
				transaction.gas_price = Some(Revive::evm_base_fee());
				let signed = ethereum.sign_transaction(
					transaction.try_into_unsigned().expect("the transaction is signable"),
				);
				let xt: UncheckedExtrinsic = generic::UncheckedExtrinsic::new_bare(
					RuntimeCall::Revive(pallet_revive::Call::eth_transact {
						payload: signed.signed_payload().clone(),
					}),
				)
				.into();

				let balance_before = <Balances as Inspect<AccountId>>::balance(&account);
				let decoded = UncheckedExtrinsic::decode(&mut &xt.encode()[..])
					.expect("the signed Ethereum payload outer extrinsic decodes");
				assert_ok!(Executive::apply_extrinsic(decoded).unwrap());
				assert_eq!(System::account_nonce(&account), nonce_before + 1);
				assert!(
					<Balances as Inspect<AccountId>>::balance(&account) < balance_before,
					"the recovered Ethereum account pays the ordinary fee"
				);
			});
	}

	#[test]
	fn asset_fee_goes_to_staking_pot() {
		assert_asset_fee_goes_to_staking_pot(|sender, call, asset_id| {
			construct_extrinsic_paying_in(sender, call, Some(asset_id))
		});
	}
}

/// `EnsureCreditClaimant` is the only path from a transaction to a claimant identity, and
/// `ClaimantKind` is the only thing that selects between the two: no extension installs an alias
/// origin, so a claim resolves the person from the signer's binding.
mod credit_claimant_origin {
	use asset_hub_paseo_runtime::{
		AliasAccounts, EnsureCreditClaimant, MembersSubscriber, Runtime, RuntimeOrigin,
	};
	use frame_support::traits::{EnsureOriginWithArg, Get};
	use indiv_pallet_alias_accounts::{AccountToAlias, AliasAccountInfo, PEOPLE_IDENTIFIER};
	use indiv_pallet_members_subscriber::types::RingCommitmentRecord;
	use indiv_pallet_nft_claims::ClaimantKind;
	use indiv_support::{
		crypto::BandersnatchVrfVerifiable,
		identity::AccountOrPerson,
		traits::{Context, ContextualAlias, PersonhoodLookup},
	};
	use parachains_common::AccountId;
	use sp_runtime::BoundedVec;
	use verifiable::{ring::RingDomainSize, GenerateVerifiable};

	const ALIAS: [u8; 32] = [9u8; 32];
	const CONTEXT: Context = [3u8; 32];
	/// Time the seeded ring roots are committed at, in seconds.
	const SOURCE_TIME: u64 = 1_000_000;

	/// Window `personhood_info` keeps accepting a superseded revision for.
	fn retention() -> u64 {
		<<Runtime as indiv_pallet_members_subscriber::Config>::OldRootRetentionDuration as Get<
			u64,
		>>::get()
	}

	fn signer() -> AccountId {
		AccountId::from([8u8; 32])
	}

	/// Records `revisions` roots for ring 0 of the people collection, numbered from 0 and all
	/// committed at [`SOURCE_TIME`]. The retention check reads only the revision numbers and their
	/// source times, so an empty ring commitment stands in for the real root.
	fn seed_ring(revisions: u32) {
		let root = BandersnatchVrfVerifiable::finish_members(
			BandersnatchVrfVerifiable::start_members(RingDomainSize::Domain11),
		);
		let roots = (0..revisions)
			.map(|revision| RingCommitmentRecord {
				root: root.clone(),
				revision,
				source_time: SOURCE_TIME,
				source_sequence: 1,
			})
			.collect::<Vec<_>>();
		MembersSubscriber::set_current_ring_roots(
			PEOPLE_IDENTIFIER,
			0,
			BoundedVec::try_from(roots).expect("revisions within MaxRecentRootsPerRing"),
		);
	}

	/// Moves the clock the retention check reads to `SOURCE_TIME + offset` seconds. Writes `Now`
	/// directly, since `set_timestamp` runs Aura's `OnTimestampSet` hook, which requires the slot
	/// to match.
	fn set_now(offset: u64) {
		pallet_timestamp::Now::<Runtime>::put(
			SOURCE_TIME.saturating_add(offset).saturating_mul(1_000),
		);
	}

	/// The alias `personhood_info` resolves for `signer()` in [`CONTEXT`].
	fn personhood_alias() -> Option<[u8; 32]> {
		<AliasAccounts as PersonhoodLookup<AccountId, _>>::personhood_info(&signer(), &CONTEXT)
			.0
			.map(|(_collection, alias)| alias)
	}

	/// Binds `signer()` to [`ALIAS`], as `set_alias_account` does for a person who proved a ring
	/// membership.
	fn bind_alias() {
		AccountToAlias::<Runtime>::insert(
			signer(),
			AliasAccountInfo {
				collection: *PEOPLE_IDENTIFIER,
				ring: 0,
				revision: 0,
				ca: ContextualAlias { alias: ALIAS, context: CONTEXT },
			},
		);
	}

	/// `try_origin`'s success value, dropping the origin it hands back on failure so this does not
	/// depend on `RuntimeOrigin` being printable.
	fn claimant(origin: RuntimeOrigin, kind: ClaimantKind) -> Option<AccountOrPerson<AccountId>> {
		EnsureCreditClaimant::try_origin(origin, &kind).ok()
	}

	#[test]
	fn a_signer_claims_what_was_awarded_to_its_account() {
		sp_io::TestExternalities::default().execute_with(|| {
			let origin = RuntimeOrigin::signed(signer());
			assert_eq!(
				claimant(origin, ClaimantKind::Account),
				Some(AccountOrPerson::Account(signer()))
			);
		});
	}

	/// Revision 0 is the ring's latest, so the binding is one both lookups accept. This is the
	/// baseline [`a_stale_binding_still_resolves_to_its_person`] moves away from.
	#[test]
	fn a_signer_claims_as_the_person_its_account_is_bound_to() {
		sp_io::TestExternalities::default().execute_with(|| {
			bind_alias();
			seed_ring(1);
			set_now(0);
			assert_eq!(personhood_alias(), Some(ALIAS));

			let origin = RuntimeOrigin::signed(signer());
			assert_eq!(
				claimant(origin, ClaimantKind::Person),
				Some(AccountOrPerson::Person(ALIAS))
			);
		});
	}

	/// Claiming as a person is what the binding authorizes, so an account without one is rejected
	/// rather than falling back to claiming as itself.
	#[test]
	fn an_unbound_signer_cannot_claim_as_a_person() {
		sp_io::TestExternalities::default().execute_with(|| {
			let origin = RuntimeOrigin::signed(signer());
			assert_eq!(claimant(origin, ClaimantKind::Person), None);
		});
	}

	/// Revision 1 supersedes the binding's revision 0 and the retention has passed, so
	/// `personhood_info` refuses the binding. The credit is awarded to the alias before the claim,
	/// so the claim still resolves the same person.
	#[test]
	fn a_stale_binding_still_resolves_to_its_person() {
		sp_io::TestExternalities::default().execute_with(|| {
			bind_alias();
			seed_ring(2);
			set_now(retention() + 1);
			assert_eq!(personhood_alias(), None);

			let origin = RuntimeOrigin::signed(signer());
			assert_eq!(
				claimant(origin, ClaimantKind::Person),
				Some(AccountOrPerson::Person(ALIAS))
			);
		});
	}

	#[test]
	fn an_unsigned_origin_cannot_claim() {
		sp_io::TestExternalities::default().execute_with(|| {
			bind_alias();
			assert_eq!(claimant(RuntimeOrigin::root(), ClaimantKind::Person), None);
			assert_eq!(claimant(RuntimeOrigin::none(), ClaimantKind::Account), None);
		});
	}
}

/// Worst-case notifier-to-subscriber calls must fit the per-XCM-message weight budget.
/// The calls arrive only via XCM Transact, so their declared dispatch weight is weighed
/// into the message; a call above the MessageQueue service weight is marked permanently
/// overweight and never executes.
mod members_subscriber_xcm_budget {
	use super::*;
	use frame_support::{dispatch::GetDispatchInfo, traits::Get};
	use indiv_pallet_members_subscriber::types::{
		RingRootOp, RingRootUpdate, RingRootUpdatesBatch,
	};
	use indiv_support::{crypto::BandersnatchVrfVerifiable, traits::RingExponent};
	use sp_runtime::BoundedVec;
	use verifiable::{ring::RingDomainSize, GenerateVerifiable};

	/// A full batch whose ring counter sits at the far end of its range, proving the
	/// weight annotation is capped rather than growing with the counter.
	fn worst_case_batch() -> RingRootUpdatesBatch<Runtime> {
		let root = BandersnatchVrfVerifiable::finish_members(
			BandersnatchVrfVerifiable::start_members(RingDomainSize::Domain11),
		);
		let max_updates =
			<Runtime as indiv_pallet_members_subscriber::Config>::MaxUpdatesPerBatch::get();
		let updates = (0..max_updates)
			.map(|i| RingRootUpdate {
				ring_index: i,
				op: RingRootOp::Built { revision: 1, root: root.clone() },
			})
			.collect::<Vec<_>>();
		RingRootUpdatesBatch {
			identifier: *indiv_pallet_alias_accounts::PEOPLE_IDENTIFIER,
			sequence: 1,
			source_time: 1,
			updates: BoundedVec::try_from(updates).expect("within MaxUpdatesPerBatch"),
			next_ring_index: u32::MAX,
		}
	}

	#[test]
	fn subscriber_calls_fit_the_xcm_message_budget() {
		sp_io::TestExternalities::default().execute_with(|| {
			let budget =
				asset_hub_paseo_runtime::dynamic_params::message_queue::MaxOnInitWeight::get()
					.expect("MQ service weight configured");

			// Transact instruction overhead is negligible next to the slack this asserts.
			let calls = [
				(
					"initialize_ring_roots",
					indiv_pallet_members_subscriber::Call::<Runtime>::initialize_ring_roots {
						ring_exponent: RingExponent::R2e9,
						roots: worst_case_batch(),
					},
				),
				(
					"process_ring_updates",
					indiv_pallet_members_subscriber::Call::<Runtime>::process_ring_updates {
						batch: worst_case_batch(),
					},
				),
				(
					"terminate_subscription",
					indiv_pallet_members_subscriber::Call::<Runtime>::terminate_subscription {},
				),
			];
			for (name, call) in calls {
				let weight = call.get_dispatch_info().call_weight;
				assert!(
					weight.all_lte(budget),
					"`{name}` worst-case weight {weight:?} exceeds the XCM message budget {budget:?}",
				);
			}
		});
	}
}

/// The removal of a credit tree, from the claim that mints its last credit to the message the game
/// chain receives. These tests run against the runtime's own configuration, not the pallet's mock.
mod credit_tree_removal {
	use super::*;
	use asset_hub_paseo_runtime::{
		Balances, CreditTreeTtl, ExistentialDeposit, NftClaims, Runtime, RuntimeEvent,
		RuntimeOrigin, Scarcity, System, XcmpQueue,
	};
	use cumulus_primitives_core::XcmpMessageSource;
	use frame_support::{pallet_prelude::TransactionSource, BoundedVec};
	use indiv_pallet_nft_claims::{ClaimantKind, CreditTrees, PendingTreeDeletions, TreeExpiries};
	use indiv_support::{
		credit_trees::{
			credit_leaf, expiry_deadline, oldest_expiry, CreditProofNode, CreditTreeBlock,
			CreditTreeDelivery, ExpiryTimestamp, NftClaimCreditTree,
		},
		identity::AccountOrPerson,
	};
	use paseo_runtime_constants::system_parachain::{ASSET_HUB_ID, PEOPLE_ID};

	const BLOCK: CreditTreeBlock = 1;
	/// The wall-clock time the delivered tree commits to. The value is arbitrary, because
	/// `due_at` derives the deadline from it.
	const TIMESTAMP: u32 = 1_000_000;

	/// The first second at which the delivered tree is past its deadline.
	fn due_at() -> u64 {
		expiry_deadline(TIMESTAMP, CreditTreeTtl::get())
	}

	fn game_chain_origin() -> RuntimeOrigin {
		cumulus_pallet_xcm::Origin::SiblingParachain(PEOPLE_ID.into()).into()
	}

	fn set_now(secs: u64) {
		pallet_timestamp::Now::<Runtime>::put(secs.saturating_mul(1_000));
	}

	/// Creates the collection and item a claim mints into, and registers it for claims as its owner
	/// does beforehand. Returns the collection's identifier.
	fn prepare_collection() -> indiv_pallet_scarcity::CollectionId {
		use frame_support::traits::fungible::Mutate;
		use indiv_pallet_nft_claims::ItemSelection;

		let owner = AccountId::from([254u8; 32]);
		Balances::set_balance(&owner, 1_000 * ExistentialDeposit::get());
		let collection = indiv_pallet_scarcity::NextCollectionId::<Runtime>::get();
		assert_ok!(Scarcity::do_create_collection(owner.clone()));
		assert_ok!(Scarcity::do_define_item(
			owner.clone(),
			collection,
			indiv_pallet_scarcity::Transferability::Transferable,
			Vec::new()
		));
		assert_ok!(NftClaims::set_collection_minter(
			RuntimeOrigin::signed(owner),
			collection,
			Some(ItemSelection::Random)
		));

		collection
	}

	/// Delivers a one-leaf tree for [`BLOCK`] that commits to `claimant`'s `credit`, as the game
	/// chain does. Returns its leaf.
	fn deliver_tree(
		claimant: &AccountOrPerson<AccountId>,
		credit: [u8; 32],
	) -> indiv_support::credit_trees::NftClaimCreditLeaf {
		let leaf = credit_leaf(claimant, &credit);
		let tree = NftClaimCreditTree {
			game_index: 0,
			root: CreditProofNode(sp_io::hashing::blake2_256(&leaf.encode())),
			leaf_count: 1,
			timestamp: TIMESTAMP,
		};
		assert_ok!(NftClaims::receive_credit_trees(
			game_chain_origin(),
			indiv_support::credit_trees::CreditTreeBatch {
				source_time: TIMESTAMP as u64,
				trees: BoundedVec::truncate_from(vec![CreditTreeDelivery {
					sequence: Some(0),
					block: BLOCK,
					tree,
				}]),
			}
		));
		leaf
	}

	fn ext() -> sp_io::TestExternalities {
		let mut ext = ExtBuilder::<Runtime>::default().with_para_id(ASSET_HUB_ID.into()).build();
		ext.execute_with(|| {
			System::set_block_number(1);
			set_now(TIMESTAMP as u64);
			open_channel_to_game_chain();
			// The router refuses a destination whose XCM version it does not know.
			assert_ok!(PolkadotXcm::force_default_xcm_version(
				RuntimeOrigin::root(),
				Some(xcm::latest::VERSION)
			));
		});
		ext
	}

	/// Opens the egress HRMP channel the deletions travel over. The router checks it before it
	/// accepts a message.
	fn open_channel_to_game_chain() {
		use cumulus_pallet_parachain_system::RelevantMessagingState;
		use cumulus_primitives_core::relay_chain::AbridgedHrmpChannel;

		let channel = AbridgedHrmpChannel {
			max_capacity: 1000,
			max_total_size: 1_000_000,
			max_message_size: 102_400,
			msg_count: 0,
			total_size: 0,
			mqc_head: None,
		};
		RelevantMessagingState::<Runtime>::put(
			cumulus_pallet_parachain_system::relay_state_snapshot::MessagingStateSnapshot {
				dmq_mqc_head: Default::default(),
				relay_dispatch_queue_remaining_capacity: Default::default(),
				ingress_channels: Vec::new(),
				egress_channels: vec![(PEOPLE_ID.into(), channel)],
			},
		);
	}

	#[test]
	fn the_last_claim_of_a_tree_queues_the_game_chains_deletion() {
		ext().execute_with(|| {
			let collection = prepare_collection();
			let claimant = AccountId::from([1u8; 32]);
			let credit = [7u8; 32];
			deliver_tree(&AccountOrPerson::Account(claimant.clone()), credit);
			assert!(TreeExpiries::<Runtime>::contains_key(ExpiryTimestamp::from(TIMESTAMP), BLOCK));

			assert_ok!(NftClaims::claim(
				RuntimeOrigin::signed(claimant),
				ClaimantKind::Account,
				BLOCK,
				credit,
				0,
				Default::default(),
				collection,
				AccountId::from([2u8; 32])
			));

			assert!(
				!CreditTrees::<Runtime>::contains_key(BLOCK),
				"the fully claimed tree is removed"
			);
			assert_eq!(PendingTreeDeletions::<Runtime>::get().to_vec(), vec![BLOCK]);
			// The spent leaf and the expiry entry that gets it removed outlive the tree.
			assert!(indiv_pallet_nft_claims::Pallet::<Runtime>::leaf_is_claimed(
				&indiv_pallet_nft_claims::ClaimedLeaves::<Runtime>::get(BLOCK),
				0
			));
			assert!(TreeExpiries::<Runtime>::contains_key(ExpiryTimestamp::from(TIMESTAMP), BLOCK));
		});
	}

	#[test]
	fn a_tree_past_its_deadline_is_swept_and_its_deletion_queued() {
		ext().execute_with(|| {
			let claimant = AccountId::from([1u8; 32]);
			deliver_tree(&AccountOrPerson::Account(claimant), [7u8; 32]);
			assert_eq!(oldest_expiry::<TreeExpiries<Runtime>, CreditTreeBlock>(), Some(TIMESTAMP));

			// One second before the tree falls due, the pallet's own check rejects the sweep.
			set_now(due_at() - 1);
			assert!(NftClaims::authorize_sweep_expired_trees(TransactionSource::Local, &TIMESTAMP)
				.is_err());

			set_now(due_at());
			assert!(NftClaims::authorize_sweep_expired_trees(TransactionSource::Local, &TIMESTAMP)
				.is_ok());
			assert_ok!(NftClaims::sweep_expired_trees(
				RuntimeOrigin::from(frame_system::RawOrigin::Authorized),
				TIMESTAMP,
				1
			));

			assert!(!CreditTrees::<Runtime>::contains_key(BLOCK));
			assert_eq!(PendingTreeDeletions::<Runtime>::get().to_vec(), vec![BLOCK]);
			assert_eq!(oldest_expiry::<TreeExpiries<Runtime>, CreditTreeBlock>(), None);
			assert!(System::events().iter().any(|record| matches!(
				record.event,
				RuntimeEvent::NftClaims(indiv_pallet_nft_claims::Event::CreditTreesExpired {
					count,
				}) if count == 1
			)));
		});
	}

	#[test]
	fn a_tree_delivered_past_its_deadline_is_not_stored() {
		ext().execute_with(|| {
			set_now(TIMESTAMP as u64 + CreditTreeTtl::get());

			let claimant = AccountId::from([1u8; 32]);
			deliver_tree(&AccountOrPerson::Account(claimant), [7u8; 32]);

			assert!(!CreditTrees::<Runtime>::contains_key(BLOCK));
			assert_eq!(oldest_expiry::<TreeExpiries<Runtime>, CreditTreeBlock>(), None);
		});
	}

	/// The message the deletions travel in has to name the dispatchable that receives them on the
	/// game chain. Only configuration makes the two chains agree, so this compares the encoded
	/// call against what next-people-paseo's own `RuntimeCall` encodes to.
	#[test]
	fn the_deletion_message_names_the_game_chains_dispatchable() {
		use xcm::latest::{Instruction, Xcm};

		ext().execute_with(|| {
			let claimant = AccountId::from([1u8; 32]);
			deliver_tree(&AccountOrPerson::Account(claimant), [7u8; 32]);
			set_now(due_at());
			assert_ok!(NftClaims::sweep_expired_trees(
				RuntimeOrigin::from(frame_system::RawOrigin::Authorized),
				TIMESTAMP,
				1
			));

			// The sweep queued the one tree delivered, so `BLOCK` is the front it left.
			assert_ok!(NftClaims::send_tree_deletions(
				RuntimeOrigin::from(frame_system::RawOrigin::Authorized),
				BLOCK,
				1
			));
			assert!(PendingTreeDeletions::<Runtime>::get().is_empty());

			// The call the pallet built, read back out of the message it queued.
			let encoded = XcmpQueue::take_outbound_messages(usize::MAX, &[])
				.into_iter()
				.find_map(|(para, data)| (u32::from(para) == PEOPLE_ID).then_some(data))
				.expect("a message went to the game chain");
			// The page carries a one-byte format prefix ahead of the versioned fragment.
			let mut bytes = &encoded[1..];
			let message: Xcm<()> = xcm::VersionedXcm::<()>::decode(&mut bytes)
				.expect("the fragment decodes")
				.try_into()
				.expect("the fragment is the latest version");
			let call = message
				.0
				.into_iter()
				.find_map(|instruction| match instruction {
					Instruction::Transact { call, .. } => Some(call.encoded().to_vec()),
					_ => None,
				})
				.expect("the XCM carries a Transact");

			let expected = (57u8, 20u8, codec::Compact(1u32), BLOCK).encode();
			assert_eq!(call, expected, "the pallet and call indices are the game chain's");
		});
	}
}

/// The alias-accounts view functions return the values that governance sets through
/// `pallet_parameters`.
mod alias_accounts_view_functions {
	use super::*;
	use asset_hub_paseo_runtime::{
		dynamic_params::alias_accounts::{AliasFee, Parameters, StaleAliasSweepInterval},
		RuntimeParameters,
	};
	use frame_support::view_functions::ViewFunction;
	use indiv_pallet_alias_accounts::{
		GetAliasFeeViewFunction, GetOffchainWorkerIntervalViewFunction,
	};
	use parachains_common::BlockNumber;

	fn set_parameter(parameter: Parameters) {
		assert_ok!(pallet_parameters::Pallet::<Runtime>::set_parameter(
			RuntimeOrigin::root(),
			RuntimeParameters::AliasAccounts(parameter)
		));
	}

	/// Runs a view function without arguments through the runtime dispatch that clients call.
	fn execute_view_function<Query: ViewFunction>() -> Query::ReturnType
	where
		Query::ReturnType: Decode,
	{
		let output = Runtime::execute_view_function(Query::id(), Vec::new())
			.expect("the runtime dispatches the view function");
		Decode::decode(&mut &output[..]).expect("the output decodes as the return type")
	}

	#[test]
	fn alias_fee_view_function_returns_the_updated_parameter() {
		sp_io::TestExternalities::default().execute_with(|| {
			assert_eq!(execute_view_function::<GetAliasFeeViewFunction<Runtime>>(), None);

			set_parameter(Parameters::AliasFee(AliasFee, Some(Some(7))));

			assert_eq!(execute_view_function::<GetAliasFeeViewFunction<Runtime>>(), Some(7));
		});
	}

	#[test]
	fn offchain_worker_interval_view_function_returns_the_interval_that_the_sweep_uses() {
		sp_io::TestExternalities::default().execute_with(|| {
			let interval = |blocks: BlockNumber| {
				set_parameter(Parameters::StaleAliasSweepInterval(
					StaleAliasSweepInterval,
					Some(blocks),
				));
				execute_view_function::<GetOffchainWorkerIntervalViewFunction<Runtime>>()
			};

			assert_eq!(interval(9), 9);
			// The runtime keeps the interval non-zero whatever governance stores.
			assert_eq!(interval(0), 1);
		});
	}
}

#[test]
fn session_key_deposit_works() {
	system_parachains_test_utils::session_key_deposit_works::<Runtime>(|owner| {
		let generated = SessionKeys::generate(&owner.encode(), None);
		(generated.keys, generated.proof.encode())
	});
}
