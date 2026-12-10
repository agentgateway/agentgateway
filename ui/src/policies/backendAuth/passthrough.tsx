import { tr } from '@/i18n';
import {
	type AuthorizationLocationDraft,
	authorizationLocationFrom,
	authorizationLocationToValue,
	CredentialLocationSetting
} from '@/policies/AuthorizationLocation';
import { cleanEmpty } from '@/policies/policyUtils';
import type { SchemaHelp } from '@/schemaHelp';

// -- Passthrough draft --

export type PassthroughDraft = { location: AuthorizationLocationDraft };

export function emptyPassthroughDraft(): PassthroughDraft {
	return { location: authorizationLocationFrom(undefined) };
}

export function passthroughDraftFromValue(value: Record<string, unknown>): PassthroughDraft {
	return { location: authorizationLocationFrom(value.location) };
}

export function passthroughDraftToValue(draft: PassthroughDraft): unknown {
	return (
		cleanEmpty({
			location: authorizationLocationToValue(draft.location)
		}) ?? {}
	);
}

export function PassthroughFields(props: {
	value: PassthroughDraft;
	help: SchemaHelp;
	onChange: (next: PassthroughDraft) => void;
}) {
	return (
		<CredentialLocationSetting
			value={props.value.location}
			help={props.help}
			defaultDescription={tr('policies.authorizationLocation.defaultBearerShort')}
			description={tr('policies.backendAuth.passthroughOverrideDescription')}
			allowExpression={false}
			onChange={location => props.onChange({ ...props.value, location })}
		/>
	);
}
