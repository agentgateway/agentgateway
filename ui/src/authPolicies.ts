type AuthKey = 'apiKey' | 'basicAuth' | 'jwtAuth';

const titles = {
	apiKey: 'API key',
	basicAuth: 'Basic auth',
	jwtAuth: 'JWT'
};

function isRecord(value: unknown): value is Record<string, unknown> {
	return Boolean(value && typeof value === 'object' && !Array.isArray(value));
}

function credentialLocation(key: AuthKey, value: Record<string, unknown>) {
	const location = key === 'basicAuth' ? value.authorizationLocation : value.location;
	if (location == null) return 'header:authorization';
	if (!isRecord(location)) return null;
	for (const type of ['header', 'queryParameter', 'cookie']) {
		const field = location[type];
		if (isRecord(field) && typeof field.name === 'string') {
			return `${type}:${type === 'header' ? field.name.toLowerCase() : field.name}`;
		}
	}
	return null;
}

export function authPolicyWarning(
	key: string,
	value: unknown,
	gateways: { name: string; policies: Partial<Record<AuthKey, unknown>> | undefined }[],
	feature?: string
) {
	if (key !== 'apiKey' && key !== 'basicAuth' && key !== 'jwtAuth') return;
	if (!isRecord(value)) return;
	const location = credentialLocation(key, value);
	if (!location) return;
	const names = gateways
		.filter(({ policies }) => {
			const gateway = policies?.[key];
			if (!isRecord(gateway) || (key === 'jwtAuth' && gateway.preserveToken === true)) return false;
			return credentialLocation(key, gateway) === location;
		})
		.map(g => g.name);
	if (!names.length) return;

	const title = feature
		? `${feature} also configures ${titles[key]}`
		: `${titles[key]} is already configured on the gateway`;
	const gateway =
		names.length === 1 ? `Gateway ${names[0]} removes` : `Gateways ${names.join(', ')} remove`;
	const outcome =
		value.mode === 'strict'
			? 'The strict route policy may reject those requests.'
			: 'The route skips the check when the credential is missing.';
	const advice =
		key === 'jwtAuth'
			? 'For independent validation, set preserveToken to true on the gateway JWT policy.'
			: `To rely on the gateway, select ${titles[key]} under Require authentication before removing the route policy. For independent checks, use different credential locations.`;
	return {
		title,
		message: `${gateway} verified credentials before the route can read them. ${outcome} ${advice}`
	};
}
