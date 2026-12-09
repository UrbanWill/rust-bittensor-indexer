// Usage: node tests/compat/check.mjs <route> < body.json
//
// Parses the body on stdin with the schema tao-data-api parses that route's response with, and
// exits 1 with the Zod issues on stderr when it fails.

import { text } from "node:stream/consumers";
import { z } from "zod";
import { pool, subnetIdentities, subnetValidator, validator, validatorSubnet } from "./tda-schemas.mjs";

// tao-data-api parses four of the bodies as an array of items and the identities as one object.
const schemas = {
	"pools": z.array(pool),
	"validators": z.array(validator),
	"subnet-validators": z.array(subnetValidator),
	"validator-subnets": z.array(validatorSubnet),
	"subnet-identities": subnetIdentities,
};

const route = process.argv[2];
const schema = Object.hasOwn(schemas, route) ? schemas[route] : undefined;
if (schema === undefined) {
	console.error(`unknown route ${JSON.stringify(route)}, expected one of ${Object.keys(schemas).join(", ")}`);
	process.exit(2);
}

const body = await text(process.stdin);
let json;
try {
	json = JSON.parse(body);
} catch (err) {
	console.error(`${route}: the body is not JSON: ${err.message}`);
	process.exit(1);
}

const result = schema.safeParse(json);
if (!result.success) {
	console.error(`${route}: the body fails tao-data-api's schema`);
	console.error(JSON.stringify(result.error.issues, null, 2));
	process.exit(1);
}
