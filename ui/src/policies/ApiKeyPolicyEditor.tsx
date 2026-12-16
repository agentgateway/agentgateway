import { Button, Input } from 'antd';
import { KeySquare } from 'lucide-react';
import { useContext, useState } from 'react';

import { LostFieldsWarning, useMergedEdits, useRowKeys } from '@/components/EditorContracts';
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
import { AdvancedSettingRow } from '@/policies/PolicyLayout';
import type { SchemaHelp } from '@/schemaHelp';

export function ApiKeyPolicyEditor(props: {
	formId?: string;
	allowLocalKeys: boolean;
	policy?: LocalAPIKeys | null;
	help: SchemaHelp;
	onSave: (value: LocalAPIKeys) => void;
}) {
	const globalKeys = useConfigResourcesByKind('identity.apiKey', {
		enabled: !props.allowLocalKeys
	});
	const llmKeys = useConfigResourcesByKind('llm.apiKey', { enabled: !props.allowLocalKeys });
	const globalCount = globalKeys.data?.resources.length;
	const llmCount = llmKeys.data?.resources.length;
	const identifyOnly = useContext(IdentifyOnlyContext);
	const [mode, setMode] = useState(
		props.policy?.mode ?? (identifyOnly ? 'permissive' : 'optional')
	);
	const [location, setLocation] = useState(() => authorizationLocationFrom(props.policy?.location));
	const [keys, setKeys] = useState(props.policy?.keys ?? []);
	const rows = useRowKeys(keys.length);
	const merged = useMergedEdits(props.policy, {
		...props.policy,
		keys: keys.length || props.policy?.keys ? keys : undefined,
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
				title="API key location"
				defaultDescription="Authorization: Bearer <key>"
				description="Choose where to read the API key from the request."
			/>
			{props.allowLocalKeys ? (
				<p className="muted-copy">
					This policy also accepts global API keys.{' '}
					<ButtonLink type="link" to="/access/api-keys">
						Manage keys
					</ButtonLink>
				</p>
			) : (
				<AdvancedSettingRow
					icon={<KeySquare size={17} />}
					title="Accepted keys"
					description={
						globalCount === undefined || llmCount === undefined
							? 'Global and LLM-only keys'
							: globalCount + llmCount === 0
								? 'No keys configured'
								: `${globalCount} global, ${llmCount} LLM-only`
					}
					action={
						<ButtonLink className="compact-action" to="/access/api-keys">
							Manage keys
						</ButtonLink>
					}
				/>
			)}
			{props.allowLocalKeys && (
				<section className="policy-editor-stack">
					<h3>Local API keys</h3>
					{keys.map((item, index) => {
						const hashed = 'keyHash' in item;
						return (
							<div className="button-row" key={rows.keys[index]}>
								<Input.Password
									required
									aria-label={`Local API key${hashed ? ' hash' : ''} ${index + 1}`}
									autoComplete="new-password"
									pattern={hashed ? 'sha256:[a-fA-F0-9]{64}' : undefined}
									value={hashed ? item.keyHash : item.key}
									onChange={event => {
										const value = event.target.value;
										setKeys(
											keys.map((entry, i) =>
												i !== index
													? entry
													: hashed
														? { ...item, keyHash: value }
														: { ...item, key: value }
											)
										);
									}}
								/>
								<Button
									onClick={() => {
										rows.remove(index);
										setKeys(keys.filter((_, i) => i !== index));
									}}
								>
									Remove
								</Button>
							</div>
						);
					})}
					<Button onClick={() => setKeys([...keys, { key: '' }])}>Add local key</Button>
				</section>
			)}
		</form>
	);
}
