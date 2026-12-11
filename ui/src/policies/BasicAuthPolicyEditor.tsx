import { Input } from 'antd';
import { useState } from 'react';

import { LostFieldsWarning, useMergedEdits } from '@/components/EditorContracts';
import { Field, FieldGroup, SegmentedControl } from '@/components/Primitives';
import type { LocalBasicAuth } from '@/gateway-config';
import {
	authorizationLocationFrom,
	authorizationLocationToValue,
	CredentialLocationSetting
} from '@/policies/AuthorizationLocation';
import {
	type SecretDraft,
	SecretField,
	secretFrom,
	secretToValue
} from '@/policies/backendAuth/common';
import { cleanEmpty } from '@/policies/policyUtils';
import type { SchemaHelp } from '@/schemaHelp';

type Mode = 'strict' | 'optional';

export function BasicAuthPolicyEditor(props: {
	formId?: string;
	basicAuth: LocalBasicAuth | null | undefined;
	help: SchemaHelp;
	saving: boolean;
	onSave: (basicAuth: LocalBasicAuth) => void;
}) {
	const initial = props.basicAuth;
	const [htpasswd, setHtpasswd] = useState<SecretDraft>(secretFrom(initial?.htpasswd));
	// A new policy starts strict; an existing one without a mode is optional.
	const [mode, setMode] = useState<Mode>(initial ? (initial.mode ?? 'optional') : 'strict');
	const [realm, setRealm] = useState(initial?.realm ?? '');
	const [location, setLocation] = useState(
		authorizationLocationFrom(initial?.authorizationLocation, { headerPrefix: 'Basic ' })
	);
	const users = secretToValue(htpasswd);
	const merged = useMergedEdits(
		initial,
		cleanEmpty({
			htpasswd: users,
			mode,
			realm: realm.trim(),
			authorizationLocation: authorizationLocationToValue(location)
		}) as LocalBasicAuth
	);
	const tip = (path: keyof LocalBasicAuth) =>
		props.help.field<LocalBasicAuth>('LocalBasicAuth', path);

	return (
		<form
			id={props.formId}
			className="policy-editor-stack"
			onSubmit={event => {
				event.preventDefault();
				props.onSave(merged.value);
			}}
		>
			<LostFieldsWarning lost={merged.lost} />
			<FieldGroup
				label="Mode"
				tooltip={tip('mode')}
				hint={props.help.variant('BasicAuthMode', mode)}
			>
				<SegmentedControl<Mode>
					ariaLabel="Mode"
					value={mode}
					options={[
						{ value: 'strict', label: 'Strict' },
						{ value: 'optional', label: 'Optional' }
					]}
					onChange={setMode}
				/>
			</FieldGroup>
			<SecretField
				label="Users"
				path="htpasswd"
				tooltip={tip('htpasswd')}
				hint="One user:hash line per user, in htpasswd format."
				value={htpasswd}
				onChange={setHtpasswd}
				placeholder={'alice:$2y$05$...\nbob:$apr1$...'}
				filePlaceholder="/etc/agentgateway/htpasswd"
				multiline
				missing={!users}
			/>
			<Field label="Realm" path="realm" tooltip={tip('realm')}>
				<Input
					value={realm}
					onChange={event => setRealm(event.target.value)}
					placeholder="Not sent"
				/>
			</Field>
			<CredentialLocationSetting
				value={location}
				help={props.help}
				defaultDescription="Default: Authorization: Basic <credentials>"
				description="Override where the credentials are read from."
				onChange={setLocation}
			/>
		</form>
	);
}
