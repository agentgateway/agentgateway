import { Input } from 'antd';
import { useState } from 'react';

import { ConfigDiffSaveActions } from '@/components/ConfigDiffDrawer';
import { LostFieldsWarning, useMergedEdits } from '@/components/EditorContracts';
import { Drawer, Field } from '@/components/Primitives';
import { ProviderIcon } from '@/components/ProviderIcon';
import { SetupStep } from '@/components/SetupStep';
import { makeEmptyLlmProvider, providerDisplayName, providerLabel } from '@/config';
import { EmailTokenizationEditor } from '@/pages/models/EmailTokenizationEditor';
import { setEmailTokenization } from '@/pages/models/emailTokenization';
import { connectionErrors, ProviderConfigEditor } from '@/pages/models/ProviderConfigEditor';
import { cleanEmpty } from '@/policies/policyUtils';
import type { SchemaHelp } from '@/schemaHelp';
import type { LlmProvider, ProviderName } from '@/types';

export function ProviderEditor(props: {
	initial: LlmProvider;
	databaseBacked: boolean;
	previousName?: string;
	help: SchemaHelp;
	saving: boolean;
	saveError?: string;
	onCancel: () => void;
	onSave: (provider: LlmProvider, previousName?: string) => void;
}) {
	const [provider, setProvider] = useState<LlmProvider>(props.initial);
	const [initialDraft] = useState(() => JSON.stringify(props.initial));
	const [saveAttempted, setSaveAttempted] = useState(false);
	const merged = useMergedEdits(
		props.previousName ? props.initial : undefined,
		cleanEmpty(provider) as LlmProvider | undefined,
		['$defs', 'LocalLLMProvider']
	);
	const preview = merged.value;
	const [step, setStep] = useState<1 | 2>(props.initial.provider ? 2 : 1);
	const { apiKeyError, workspaceError } = connectionErrors({
		...provider,
		auth: provider.defaults?.auth
	});
	const label = providerLabel(provider.provider);
	function validate() {
		setSaveAttempted(true);
		if (!provider.provider) {
			setStep(1);
			return false;
		}
		if (!provider.name.trim() || apiKeyError || workspaceError) {
			setStep(2);
			return false;
		}
		return true;
	}

	function providerEditor(section: 'provider' | 'credentials') {
		return (
			<ProviderConfigEditor
				provider={provider.provider}
				params={provider.params}
				auth={provider.defaults?.auth}
				help={props.help}
				section={section}
				onProviderReselect={() => setStep(2)}
				workspaceError={saveAttempted ? workspaceError : null}
				apiKeyError={saveAttempted ? apiKeyError : null}
				onProviderChange={(nextProvider, params) => {
					if (section === 'provider') {
						setSaveAttempted(false);
						setStep(2);
					}

					setProvider(current => ({
						...current,
						provider: nextProvider,
						params
					}));
				}}
				onParamsChange={params => setProvider(current => ({ ...current, params }))}
				onAuthChange={auth =>
					setProvider(current => ({
						...current,
						defaults: auth
							? { ...(current.defaults ?? {}), auth }
							: removeProviderAuth(current.defaults)
					}))
				}
			/>
		);
	}

	return (
		<Drawer
			title={props.previousName ? 'Edit provider' : 'Add provider'}
			onClose={props.onCancel}
			dirty={JSON.stringify(provider) !== initialDraft}
			saving={props.saving}
			error={props.saveError}
			raw={{
				schemaPath: ['$defs', 'LocalLLMProvider'],
				value: () => preview ?? provider,
				onChange: value => {
					setProvider(value as LlmProvider);
					setStep((value as LlmProvider).provider ? 2 : 1);
					merged.reset(value);
				},
				empty: makeEmptyLlmProvider()
			}}
			footer={requestClose => (
				<ConfigDiffSaveActions
					allowHybridWrite={props.databaseBacked}
					resourceDiff={{
						original: props.previousName ? props.initial : {},
						modified: preview ?? {}
					}}
					diffTitle="Provider resource diff"
					saveLabel="Save provider"
					saving={props.saving}
					saveDisabled={!provider.provider}
					onCancel={requestClose}
					onSave={() => {
						if (validate()) props.onSave(preview ?? provider, props.previousName);
					}}
					beforeDiff={validate}
				/>
			)}
		>
			<LostFieldsWarning lost={merged.lost} />

			<SetupStep
				number={1}
				title="Provider"
				open={step === 1}
				done={!!provider.provider}
				summary={
					<>
						<ProviderIcon provider={label as ProviderName} />
						{providerDisplayName(label)}
					</>
				}
				onOpen={() => setStep(1)}
			>
				{providerEditor('provider')}
			</SetupStep>
			<SetupStep
				number={2}
				title="Connect"
				keepMounted={Boolean(provider.provider)}
				open={step === 2}
				done={!!provider.provider}
				summary={provider.name}
				onOpen={() => setStep(2)}
			>
				<Field
					label="Provider name"
					path="name"
					tooltip={props.help.field<LlmProvider>(
						'LocalLLMProvider',
						'name',
						'Models reference this name from their provider field.'
					)}
				>
					<Input
						value={provider.name}
						onChange={event => setProvider({ ...provider, name: event.target.value })}
						placeholder="openai-prod"
					/>
				</Field>

				{providerEditor('credentials')}
			</SetupStep>
			{provider.provider ? (
				<EmailTokenizationEditor
					value={provider.defaults?.guardrails?.tokenization?.email}
					scope="provider"
					disabled={props.saving}
					onChange={email =>
						setProvider(current => {
							const defaults = { ...current.defaults };
							const guardrails = setEmailTokenization(defaults.guardrails, email);
							if (guardrails) defaults.guardrails = guardrails;
							else delete defaults.guardrails;
							return { ...current, defaults: Object.keys(defaults).length ? defaults : undefined };
						})
					}
				/>
			) : null}
		</Drawer>
	);
}

function removeProviderAuth(defaults: LlmProvider['defaults']) {
	if (!defaults) return null;
	const next = { ...defaults, auth: null };
	return Object.values(next).some(value => value !== null && value !== undefined) ? next : null;
}
