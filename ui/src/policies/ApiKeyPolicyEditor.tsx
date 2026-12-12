import { useContext, useState } from 'react';

import { LostFieldsWarning, useMergedEdits } from '@/components/EditorContracts';
import { ButtonLink } from '@/components/Primitives';
import type { LocalAPIKeys } from '@/gateway-config';
import { ValidationMode } from '@/policies/AuthenticationFields';
import {
	authorizationLocationFrom,
	authorizationLocationToValue,
	CredentialLocationSetting
} from '@/policies/AuthorizationLocation';
import { IdentifyOnlyContext } from '@/policies/IdentifyOnly';
import type { SchemaHelp } from '@/schemaHelp';

export function ApiKeyPolicyEditor(props: {
	formId?: string;
	policy?: LocalAPIKeys | null;
	help: SchemaHelp;
	onSave: (value: LocalAPIKeys) => void;
}) {
	const identifyOnly = useContext(IdentifyOnlyContext);
	const [mode, setMode] = useState(
		props.policy?.mode ?? (identifyOnly ? 'permissive' : 'optional')
	);
	const [location, setLocation] = useState(() => authorizationLocationFrom(props.policy?.location));
	const merged = useMergedEdits(props.policy, {
		...props.policy,
		mode,
		location: authorizationLocationToValue(location)
	});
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
			<p>
				All global API keys are accepted by this policy.{' '}
				<ButtonLink to="/access/api-keys">Manage API keys</ButtonLink>
			</p>
			{!identifyOnly && (
				<ValidationMode
					value={mode}
					onChange={setMode}
					tooltip={props.help.field<LocalAPIKeys>('LocalAPIKeys', 'mode')}
				/>
			)}
			<CredentialLocationSetting
				help={props.help}
				value={location}
				onChange={setLocation}
				defaultDescription="By default, callers send Authorization: Bearer key."
				description="Choose where to read the API key from the request."
			/>
		</form>
	);
}
