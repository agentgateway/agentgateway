import { KeySquare, SlidersHorizontal } from 'lucide-react';
import { useContext, useState } from 'react';

import { LostFieldsWarning, useMergedEdits } from '@/components/EditorContracts';
import { ButtonLink } from '@/components/Primitives';
import type { LocalAPIKeys } from '@/gateway-config';
import { useConfigResourcesByKind } from '@/hooks';
import { ValidationMode } from '@/policies/AuthenticationFields';
import {
	authorizationLocationFrom,
	authorizationLocationToValue,
	CredentialLocationSetting
} from '@/policies/AuthorizationLocation';
import { IdentifyOnlyContext } from '@/policies/IdentifyOnly';
import { AdvancedSettingRow, CollapsiblePolicySection } from '@/policies/PolicyLayout';
import type { SchemaHelp } from '@/schemaHelp';

export function ApiKeyPolicyEditor(props: {
	formId?: string;
	llm: boolean;
	policy?: LocalAPIKeys | null;
	help: SchemaHelp;
	onSave: (value: LocalAPIKeys) => void;
}) {
	const globalKeys = useConfigResourcesByKind('identity.apiKey');
	const llmKeys = useConfigResourcesByKind('llm.apiKey', { enabled: props.llm });
	const globalCount = globalKeys.data?.resources.length;
	const llmCount = llmKeys.data?.resources.length;
	const localCount = props.policy?.keys?.length ?? 0;
	let accepted = props.llm ? 'Global and LLM-only keys' : 'Global keys';
	if (globalCount !== undefined && (!props.llm || llmCount !== undefined)) {
		accepted = props.llm
			? `${globalCount} global, ${llmCount} LLM-only`
			: `${globalCount} global ${globalCount === 1 ? 'key' : 'keys'}`;
	}
	if (localCount) accepted += ` + ${localCount} local (edit in Raw YAML)`;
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
			{merged.warning}
			<LostFieldsWarning lost={merged.lost} />
			<AdvancedSettingRow
				icon={<KeySquare size={17} />}
				title="Accepted keys"
				description={accepted}
				action={
					<ButtonLink className="compact-action" to="/access/api-keys">
						Manage API keys
					</ButtonLink>
				}
			/>
			{!identifyOnly && (
				<ValidationMode
					value={mode}
					onChange={setMode}
					tooltip={props.help.field<LocalAPIKeys>('LocalAPIKeys', 'mode')}
				/>
			)}
			<CollapsiblePolicySection
				icon={<SlidersHorizontal size={17} />}
				title="Advanced"
				defaultOpen={location.mode !== 'default'}
			>
				<CredentialLocationSetting
					help={props.help}
					value={location}
					onChange={setLocation}
					title="API key location"
					defaultDescription="Authorization: Bearer <key>"
					description="Choose where to read the API key from the request."
				/>
			</CollapsiblePolicySection>
		</form>
	);
}
