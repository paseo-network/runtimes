// Copyright (C) Parity Technologies and the various Polkadot contributors, see Contributions.md
// for a list of specific contributors.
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

use crate::{
	xcm_config::{AssetHubLocation, LocationToAccountId, RelayChainLocation},
	AccumulateForward, Balances, Block, ExistentialDeposit, Identity,
	PasWeightToFee as WeightToFee, Runtime, RuntimeCall, RuntimeOrigin, SessionKeys,
};
use codec::Encode;
use cumulus_primitives_core::relay_chain::AccountId;
use sp_core::crypto::Ss58Codec;
use xcm::prelude::*;
use xcm_runtime_apis::conversions::LocationToAccountHelper;

use frame_support::{assert_err, assert_ok};
use parachains_runtimes_test_utils::GovernanceOrigin;
use sp_runtime::Either;

const ALICE: [u8; 32] = [1u8; 32];

#[test]
fn location_conversion_works() {
	let alice_32 = AccountId32 { network: None, id: AccountId::from(ALICE).into() };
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
		let expected =
			AccountId::from_string(tc.expected_account_id_str).expect("Invalid AccountId string");

		let got = LocationToAccountHelper::<AccountId, LocationToAccountId>::convert_location(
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
		WeightToFee<Runtime>,
	>();
}

#[test]
fn governance_authorize_upgrade_works() {
	use paseo_runtime_constants::system_parachain::COLLECTIVES_ID;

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
		Either::Right(InstructionError { index: 0, error: XcmError::Barrier })
	);

	// no - Collectives
	assert_err!(
		parachains_runtimes_test_utils::test_cases::can_governance_authorize_upgrade::<
			Runtime,
			RuntimeOrigin,
		>(GovernanceOrigin::Location(Location::new(1, Parachain(COLLECTIVES_ID)))),
		Either::Right(InstructionError { index: 0, error: XcmError::Barrier })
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

	// ok - AssetHub
	assert_ok!(parachains_runtimes_test_utils::test_cases::can_governance_authorize_upgrade::<
		Runtime,
		RuntimeOrigin,
	>(GovernanceOrigin::Location(AssetHubLocation::get())));
}

#[test]
fn coinage_parameters_reach_the_pallet() {
	use crate::{
		parameters::{dynamic_params::coinage, RuntimeParameters},
		Coinage, Parameters, RuntimeGenesisConfig, UNITS,
	};
	use sp_runtime::BuildStorage;

	let set = |parameter| {
		assert_ok!(Parameters::set_parameter(
			RuntimeOrigin::root(),
			RuntimeParameters::Coinage(parameter)
		));
	};

	let mut ext = sp_io::TestExternalities::new(
		RuntimeGenesisConfig::default().build_storage().expect("runtime genesis builds"),
	);
	ext.execute_with(|| {
		// GIVEN the defaults.
		assert_eq!(Coinage::get_maximum_age(), 16);
		assert_eq!(Coinage::get_unload_token_allowance_per_time_period_for_people(), 20 * UNITS);
		assert_eq!(
			Coinage::get_unload_token_allowance_per_time_period_for_lite_people(),
			10 * UNITS
		);
		assert_eq!(Coinage::get_max_free_unload_tokens_per_time_period(), 1000);

		// WHEN Root sets each parameter.
		set(coinage::Parameters::MaximumAge(coinage::MaximumAge, Some(32)));
		set(coinage::Parameters::UnloadTokenAllowancePerTimePeriodForPeople(
			coinage::UnloadTokenAllowancePerTimePeriodForPeople,
			Some(40 * UNITS),
		));
		set(coinage::Parameters::UnloadTokenAllowancePerTimePeriodForLitePeople(
			coinage::UnloadTokenAllowancePerTimePeriodForLitePeople,
			Some(0),
		));
		set(coinage::Parameters::MaxFreeUnloadTokensPerTimePeriod(
			coinage::MaxFreeUnloadTokensPerTimePeriod,
			Some(5),
		));

		// THEN coinage reads the new values.
		assert_eq!(Coinage::get_maximum_age(), 32);
		assert_eq!(Coinage::get_unload_token_allowance_per_time_period_for_people(), 40 * UNITS);
		assert_eq!(Coinage::get_unload_token_allowance_per_time_period_for_lite_people(), 0);
		assert_eq!(Coinage::get_max_free_unload_tokens_per_time_period(), 5);

		// The maximum age is kept at 2 or more.
		set(coinage::Parameters::MaximumAge(coinage::MaximumAge, Some(0)));
		assert_eq!(Coinage::get_maximum_age(), 2);
	});
}

#[test]
fn session_key_deposit_works() {
	system_parachains_test_utils::session_key_deposit_works::<Runtime>(|owner| {
		let generated = SessionKeys::generate(&owner.encode(), None);
		(generated.keys, generated.proof.encode())
	});
}

#[test]
fn identity_slashes_accumulate_instead_of_being_burned() {
	use crate::people::IdentityInfo;
	use frame_support::traits::{
		fungible::{Inspect, Mutate},
		ReservableCurrency,
	};
	use parachains_runtimes_test_utils::ExtBuilder;

	ExtBuilder::<Runtime>::default().build().execute_with(|| {
		// GIVEN the accumulation account funded with its ED, as done out of band before upgrade.
		let ed: crate::Balance = ExistentialDeposit::get();
		let accumulation_account = AccumulateForward::accumulation_account();
		assert_ok!(Balances::mint_into(&accumulation_account, ed));
		let carol = AccountId::from([3u8; 32]);
		assert_ok!(Balances::mint_into(&carol, 100 * crate::UNITS));
		assert_ok!(Identity::set_identity(
			RuntimeOrigin::signed(carol.clone()),
			Box::new(IdentityInfo::default())
		));
		let deposit = <Balances as ReservableCurrency<_>>::reserved_balance(&carol);
		assert!(deposit > 0);
		let accumulated_before = Balances::balance(&accumulation_account);
		let issuance_before = Balances::total_issuance();

		// WHEN an identity is killed, slashing its deposit.
		assert_ok!(Identity::kill_identity(RuntimeOrigin::root(), carol.clone().into()));

		// THEN the slash reaches the accumulation account and is not burnt.
		assert_eq!(Balances::balance(&accumulation_account), accumulated_before + deposit);
		assert_eq!(Balances::total_issuance(), issuance_before);
	});
}

#[test]
fn dust_accumulates_instead_of_being_burned() {
	use parachains_runtimes_test_utils::ExtBuilder;

	ExtBuilder::<Runtime>::default().build().execute_with(
		system_parachains_test_utils::dust_accumulates_instead_of_being_burned::<Runtime>,
	);
}

#[test]
fn forward_period_counts_relay_blocks() {
	use parachains_runtimes_test_utils::ExtBuilder;

	ExtBuilder::<Runtime>::default().build().execute_with(|| {
		system_parachains_test_utils::forward_period_counts_relay_blocks::<Runtime>(
			paseo_runtime_constants::time::HOURS,
		)
	});
}
