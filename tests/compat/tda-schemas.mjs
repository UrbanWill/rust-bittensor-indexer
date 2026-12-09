// What tao-data-api accepts from each compat route, restated from its parsers at the commit in
// TDA_COMMIT. A key marked optional may be absent there. Every other key must be present.
import { z } from "zod";

const numberOrString = z.union([z.number(), z.string()]);
const text = z.string().nullable();
const apy = z.number().nullable();

export const pool = z.object({
	netuid: z.number(),
	total_tao: numberOrString,
	total_alpha: numberOrString,
	price: numberOrString,
	price_change_1_day: numberOrString,
	market_cap: numberOrString,
	tao_volume_24_hr: numberOrString,
});

export const validator = z.object({
	hotkey: z.string(),
	name: text,
	global_weighted_stake: z.string(),
	global_nominators: z.number(),
	active_subnets: z.number(),
	rank: z.number(),
});

const stake = {
	stake: z.string(),
	thirty_day_apy: apy,
	thirty_day_apy_gross: apy.optional(),
};

export const subnetValidator = z.object({ hotkey: z.string(), ...stake });

export const validatorSubnet = z.object({ netuid: z.number(), ...stake });

export const subnetIdentities = z.object({
	subnets: z.array(
		z.object({
			netuid: z.number().int(),
			name: text,
			description: text,
			url: text,
			githubRepo: text,
			discord: text,
			contact: text,
			logoUrl: text,
			additional: text,
		}),
	),
});
