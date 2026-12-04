# Shape changes since spec 219

Each spec in `fixtures/specs.csv` where an item we read or decode changed from the spec before it: a type, compared by field names and primitive types, a storage entry's default value, or an event's `pallet/variant` index. `cargo run -p bt-indexer -- metadata diff > docs/shape-changes.md` writes this file.

| spec | item | change |
|---|---|---|
| 233 | `storage SubtensorModule.AlphaDividendsPerSubnet` | appeared |
| 233 | `storage SubtensorModule.IdentitiesV2` | appeared |
| 233 | `storage SubtensorModule.SubnetAlphaIn` | appeared |
| 233 | `storage SubtensorModule.SubnetAlphaOut` | appeared |
| 233 | `storage SubtensorModule.SubnetMovingPrice` | appeared |
| 233 | `storage SubtensorModule.SubnetTAO` | appeared |
| 233 | `storage SubtensorModule.SubnetVolume` | appeared |
| 233 | `storage SubtensorModule.TaoWeight` | appeared |
| 233 | `storage SubtensorModule.TotalHotkeyAlpha` | appeared |
| 233 | `event SubtensorModule.ColdkeySwapped` | index: 7/64 -> 7/65; swap_cost: none -> u64 |
| 233 | `event SubtensorModule.HotkeySwapped` | index: 7/59 -> 7/61 |
| 233 | `event SubtensorModule.StakeAdded` | 1: u64 -> AccountId32([u8; 32]); 2: none -> u64; 3: none -> u64; 4: none -> u16 |
| 233 | `event SubtensorModule.StakeMoved` | appeared |
| 233 | `event SubtensorModule.StakeRemoved` | 1: u64 -> AccountId32([u8; 32]); 2: none -> u64; 3: none -> u64; 4: none -> u16 |
| 233 | `event SubtensorModule.StakeSwapped` | appeared |
| 233 | `event SubtensorModule.StakeTransferred` | appeared |
| 252 | `event SubtensorModule.ColdkeySwapped` | index: 7/65 -> 7/63 |
| 252 | `event SubtensorModule.HotkeySwapped` | index: 7/61 -> 7/59 |
| 252 | `event SubtensorModule.StakeSwapped` | index: 7/86 -> 7/83 |
| 252 | `event SubtensorModule.StakeTransferred` | index: 7/85 -> 7/82 |
| 257 | `event SubtensorModule.AlphaBurned` | appeared |
| 257 | `event SubtensorModule.AlphaRecycled` | appeared |
| 257 | `event SubtensorModule.StakeAdded` | 5: none -> u64 |
| 257 | `event SubtensorModule.StakeRemoved` | 5: none -> u64 |
| 261 | `storage SubtensorModule.TotalHotkeyAlphaLastEpoch` | appeared |
| 273 | `event SubtensorModule.AlphaBurned` | index: 7/88 -> 7/102 |
| 273 | `event SubtensorModule.AlphaRecycled` | index: 7/87 -> 7/101 |
| 273 | `event SubtensorModule.ColdkeySwapped` | index: 7/63 -> 7/77 |
| 273 | `event SubtensorModule.HotkeySwapped` | index: 7/59 -> 7/73 |
| 273 | `event SubtensorModule.StakeMoved` | index: 7/4 -> 7/16 |
| 273 | `event SubtensorModule.StakeSwapped` | index: 7/83 -> 7/97 |
| 273 | `event SubtensorModule.StakeTransferred` | index: 7/82 -> 7/96 |
| 276 | `event SubtensorModule.HotkeySwappedOnSubnet` | appeared |
| 290 | `storage SubtensorModule.SubnetAlphaInProvided` | appeared |
| 290 | `storage SubtensorModule.SubnetIdentitiesV3` | appeared |
| 290 | `storage SubtensorModule.SubnetTaoProvided` | appeared |
| 290 | `api SwapRuntimeApi.current_alpha_price` | appeared |
| 290 | `event SubtensorModule.AlphaBurned` | index: 7/102 -> 7/90 |
| 290 | `event SubtensorModule.AlphaRecycled` | index: 7/101 -> 7/89 |
| 290 | `event SubtensorModule.ColdkeySwapped` | index: 7/77 -> 7/65 |
| 290 | `event SubtensorModule.HotkeySwapped` | index: 7/73 -> 7/61 |
| 290 | `event SubtensorModule.HotkeySwappedOnSubnet` | index: 7/107 -> 7/95 |
| 290 | `event SubtensorModule.StakeMoved` | index: 7/16 -> 7/4 |
| 290 | `event SubtensorModule.StakeSwapped` | index: 7/97 -> 7/85 |
| 290 | `event SubtensorModule.StakeTransferred` | index: 7/96 -> 7/84 |
| 290 | `event Swap.LiquidityAdded` | appeared |
| 290 | `event Swap.LiquidityModified` | appeared |
| 290 | `event Swap.LiquidityRemoved` | appeared |
| 320 | `event SubtensorModule.AlphaBurned` | index: 7/90 -> 7/93 |
| 320 | `event SubtensorModule.AlphaRecycled` | index: 7/89 -> 7/92 |
| 320 | `event SubtensorModule.ColdkeySwapped` | index: 7/65 -> 7/68 |
| 320 | `event SubtensorModule.HotkeySwapped` | index: 7/61 -> 7/64 |
| 320 | `event SubtensorModule.HotkeySwappedOnSubnet` | index: 7/95 -> 7/98 |
| 320 | `event SubtensorModule.StakeSwapped` | index: 7/85 -> 7/88 |
| 320 | `event SubtensorModule.StakeTransferred` | index: 7/84 -> 7/87 |
| 334 | `event SubtensorModule.AlphaBurned` | index: 7/93 -> 7/91 |
| 334 | `event SubtensorModule.AlphaRecycled` | index: 7/92 -> 7/90 |
| 334 | `event SubtensorModule.ColdkeySwapped` | index: 7/68 -> 7/66 |
| 334 | `event SubtensorModule.HotkeySwapped` | index: 7/64 -> 7/63 |
| 334 | `event SubtensorModule.HotkeySwappedOnSubnet` | index: 7/98 -> 7/96 |
| 334 | `event SubtensorModule.RootClaimed` | appeared |
| 334 | `event SubtensorModule.StakeSwapped` | index: 7/88 -> 7/86 |
| 334 | `event SubtensorModule.StakeTransferred` | index: 7/87 -> 7/85 |
| 365 | `event SubtensorModule.RootClaimed` | index: 7/107 -> 7/108 |
| 372 | `event SubtensorModule.AlphaBurned` | index: 7/91 -> 7/92 |
| 372 | `event SubtensorModule.AlphaRecycled` | index: 7/90 -> 7/91 |
| 372 | `event SubtensorModule.ColdkeySwapped` | index: 7/66 -> 7/67 |
| 372 | `event SubtensorModule.HotkeySwapped` | index: 7/63 -> 7/64 |
| 372 | `event SubtensorModule.HotkeySwappedOnSubnet` | index: 7/96 -> 7/97 |
| 372 | `event SubtensorModule.RootClaimed` | index: 7/108 -> 7/109 |
| 372 | `event SubtensorModule.StakeSwapped` | index: 7/86 -> 7/87 |
| 372 | `event SubtensorModule.StakeTransferred` | index: 7/85 -> 7/86 |
| 385 | `event SubtensorModule.AlphaBurned` | index: 7/92 -> 7/95 |
| 385 | `event SubtensorModule.AlphaRecycled` | index: 7/91 -> 7/94 |
| 385 | `event SubtensorModule.ColdkeySwapped` | index: 7/67 -> 7/69; swap_cost: u64 -> none |
| 385 | `event SubtensorModule.HotkeySwappedOnSubnet` | index: 7/97 -> 7/100 |
| 385 | `event SubtensorModule.RootClaimed` | index: 7/109 -> 7/112 |
| 385 | `event SubtensorModule.StakeSwapped` | index: 7/87 -> 7/90 |
| 385 | `event SubtensorModule.StakeTransferred` | index: 7/86 -> 7/89 |
| 391 | `api SwapRuntimeApi.current_alpha_price_all` | appeared |
| 411 | `event SubtensorModule.AlphaBurned` | index: 7/95 -> 7/96 |
| 411 | `event SubtensorModule.AlphaRecycled` | index: 7/94 -> 7/95 |
| 411 | `event SubtensorModule.ColdkeySwapped` | index: 7/69 -> 7/70 |
| 411 | `event SubtensorModule.HotkeySwapped` | index: 7/64 -> 7/65 |
| 411 | `event SubtensorModule.HotkeySwappedOnSubnet` | index: 7/100 -> 7/101 |
| 411 | `event SubtensorModule.RootClaimed` | index: 7/112 -> 7/113 |
| 411 | `event SubtensorModule.StakeSwapped` | index: 7/90 -> 7/91 |
| 411 | `event SubtensorModule.StakeTransferred` | index: 7/89 -> 7/90 |
| 423 | `storage SubtensorModule.SubnetAlphaInProvided` | removed |
| 423 | `storage SubtensorModule.SubnetTaoProvided` | removed |
| 423 | `event SubtensorModule.AlphaBurned` | index: 7/96 -> 7/97 |
| 423 | `event SubtensorModule.AlphaRecycled` | index: 7/95 -> 7/96 |
| 423 | `event SubtensorModule.ColdkeySwapped` | index: 7/70 -> 7/71 |
| 423 | `event SubtensorModule.HotkeySwapped` | index: 7/65 -> 7/66 |
| 423 | `event SubtensorModule.HotkeySwappedOnSubnet` | index: 7/101 -> 7/102 |
| 423 | `event SubtensorModule.RootClaimed` | index: 7/113 -> 7/114 |
| 423 | `event SubtensorModule.StakeSwapped` | index: 7/91 -> 7/92 |
| 423 | `event SubtensorModule.StakeTransferred` | index: 7/90 -> 7/91 |
| 423 | `event Swap.LiquidityAdded` | removed |
| 423 | `event Swap.LiquidityModified` | removed |
| 423 | `event Swap.LiquidityRemoved` | removed |
| 432 | `storage SubtensorModule.AlphaDividendsPerSubnet` | key 1 Identity: u16 -> NetUid(u16); value: u64 -> AlphaBalance(u64) |
| 432 | `storage SubtensorModule.Delegates` | value: u16 -> PerU16(u16) |
| 432 | `storage SubtensorModule.LastMechansimStepBlock` | key 1 Identity: u16 -> NetUid(u16) |
| 432 | `storage SubtensorModule.NetworksAdded` | key 1 Identity: u16 -> NetUid(u16) |
| 432 | `storage SubtensorModule.SubnetAlphaIn` | key 1 Identity: u16 -> NetUid(u16); value: u64 -> AlphaBalance(u64) |
| 432 | `storage SubtensorModule.SubnetAlphaOut` | key 1 Identity: u16 -> NetUid(u16); value: u64 -> AlphaBalance(u64) |
| 432 | `storage SubtensorModule.SubnetIdentitiesV3` | key 1 Blake2_128Concat: u16 -> NetUid(u16) |
| 432 | `storage SubtensorModule.SubnetMovingPrice` | key 1 Identity: u16 -> NetUid(u16) |
| 432 | `storage SubtensorModule.SubnetTAO` | key 1 Identity: u16 -> NetUid(u16); value: u64 -> TaoBalance(u64) |
| 432 | `storage SubtensorModule.SubnetVolume` | key 1 Identity: u16 -> NetUid(u16) |
| 432 | `storage SubtensorModule.TotalHotkeyAlpha` | key 2 Identity: u16 -> NetUid(u16); value: u64 -> AlphaBalance(u64) |
| 432 | `storage SubtensorModule.TotalHotkeyAlphaLastEpoch` | key 2 Identity: u16 -> NetUid(u16); value: u64 -> AlphaBalance(u64) |
| 432 | `api SwapRuntimeApi.current_alpha_price` | netuid: u16 -> NetUid(u16) |
| 432 | `api SwapRuntimeApi.current_alpha_price_all` | output: Vec<SubnetPrice { netuid: u16, price: u64 }> -> Vec<SubnetPrice { netuid: NetUid(u16), price: u64 }> |
| 432 | `event Balances.Transfer` | amount: u64 -> TaoBalance(u64) |
| 432 | `event SubtensorModule.AlphaBurned` | 2: u64 -> AlphaBalance(u64); 3: u16 -> NetUid(u16) |
| 432 | `event SubtensorModule.AlphaRecycled` | 2: u64 -> AlphaBalance(u64); 3: u16 -> NetUid(u16) |
| 432 | `event SubtensorModule.HotkeySwappedOnSubnet` | netuid: u16 -> NetUid(u16) |
| 432 | `event SubtensorModule.NetworkAdded` | 0: u16 -> NetUid(u16) |
| 432 | `event SubtensorModule.NetworkDissolveCleanupCompleted` | appeared |
| 432 | `event SubtensorModule.NetworkRemoved` | 0: u16 -> NetUid(u16) |
| 432 | `event SubtensorModule.StakeAdded` | 2: u64 -> TaoBalance(u64); 3: u64 -> AlphaBalance(u64); 4: u16 -> NetUid(u16) |
| 432 | `event SubtensorModule.StakeMoved` | 2: u16 -> NetUid(u16); 4: u16 -> NetUid(u16); 5: u64 -> TaoBalance(u64) |
| 432 | `event SubtensorModule.StakeRemoved` | 2: u64 -> TaoBalance(u64); 3: u64 -> AlphaBalance(u64); 4: u16 -> NetUid(u16) |
| 432 | `event SubtensorModule.StakeSwapped` | 2: u16 -> NetUid(u16); 3: u16 -> NetUid(u16); 4: u64 -> TaoBalance(u64) |
| 432 | `event SubtensorModule.StakeTransferred` | 3: u16 -> NetUid(u16); 4: u16 -> NetUid(u16); 5: u64 -> TaoBalance(u64) |
| 441 | `storage SubtensorModule.BasketRate` | appeared |
| 441 | `api BetaBasketRuntimeApi.get_all_validator_baskets` | appeared |
| 441 | `event SubtensorModule.AlphaBurned` | index: 7/97 -> 7/98 |
| 441 | `event SubtensorModule.AlphaRecycled` | index: 7/96 -> 7/97 |
| 441 | `event SubtensorModule.BasketClaimed` | appeared |
| 441 | `event SubtensorModule.BasketDeposited` | appeared |
| 441 | `event SubtensorModule.BasketHoldingConverted` | appeared |
| 441 | `event SubtensorModule.BasketStakedIn` | appeared |
| 441 | `event SubtensorModule.ColdkeySwapped` | index: 7/71 -> 7/72 |
| 441 | `event SubtensorModule.HotkeySwapped` | index: 7/66 -> 7/67 |
| 441 | `event SubtensorModule.HotkeySwappedOnSubnet` | index: 7/102 -> 7/103 |
| 441 | `event SubtensorModule.NetworkDissolveCleanupCompleted` | index: 7/122 -> 7/126 |
| 441 | `event SubtensorModule.RootClaimed` | index: 7/114 -> 7/115; tao: none -> TaoBalance(u64) |
| 441 | `event SubtensorModule.StakeSwapped` | index: 7/92 -> 7/93 |
| 441 | `event SubtensorModule.StakeTransferred` | index: 7/91 -> 7/92 |
| 464 | `api BetaBasketRuntimeApi.get_all_validator_baskets` | output: Vec<BasketSummary { hotkey: AccountId32([u8; 32]), nav_tao: TaoBalance(u64), spot_nav_tao: TaoBalance(u64), shares: u64, deposited_tao: TaoBalance(u64), redeemed_tao: TaoBalance(u64), weights: Vec<(NetUid(u16), u16)>, holdings: Vec<BasketHolding { netuid: NetUid(u16), alpha: AlphaBalance(u64), spot_tao: TaoBalance(u64), realizable_tao: TaoBalance(u64) }> }> -> Vec<BasketSummary { hotkey: AccountId32([u8; 32]), nav_tao: TaoBalance(u64), spot_nav_tao: TaoBalance(u64), shares: u64, deposited_tao: TaoBalance(u64), redeemed_tao: TaoBalance(u64), holdings: Vec<BasketHolding { netuid: NetUid(u16), alpha: AlphaBalance(u64), spot_tao: TaoBalance(u64), realizable_tao: TaoBalance(u64) }> }> |
