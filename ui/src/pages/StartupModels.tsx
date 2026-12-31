import { Input, Select } from 'antd';
import { Check } from 'lucide-react';
import { useState } from 'react';

import type { ModelHints } from '@/api/runtimeApi';
import { CloudRegionCombobox } from '@/components/CloudRegionCombobox';
import { Field } from '@/components/Primitives';
import { ProviderIcon } from '@/components/ProviderIcon';
import { providerDisplayName } from '@/config';
import { apiKeyProviders } from '@/providerName';
import type { LlmModel, LlmParams } from '@/types';

type Provider = Extract<LlmModel['provider'], string>;

const fields = {
	bedrock: [['awsRegion', 'AWS region']],
	vertex: [
		['vertexProject', 'Vertex project'],
		['vertexRegion', 'Vertex region']
	],
	azure: [['azureResourceName', 'Azure OpenAI resource name']],
	databricks: [['databricksWorkspace', 'Databricks workspace host']]
} as const;

export function useStartupModels(hints?: ModelHints) {
	const [selected, setSelected] = useState<Partial<Record<Provider, string>>>({});
	const [values, setValues] = useState<LlmParams>({});
	const defaults: LlmParams = {
		awsRegion: hints?.clouds?.aws.region,
		vertexProject: hints?.clouds?.gcp.project,
		vertexRegion: hints?.clouds?.gcp.location
	};
	const sources = new Map<Provider, string[]>();
	function add(provider: Provider, source: string) {
		sources.set(provider, [...(sources.get(provider) ?? []), source]);
	}
	if (hints) {
		for (const name of hints.apiKeyEnvVars) {
			if (Object.hasOwn(apiKeyProviders, name)) add(apiKeyProviders[name], name);
		}
		if (hints.clouds?.aws.credentials) add('bedrock', 'AWS credentials');
		if (hints.clouds?.gcp.credentials) add('vertex', 'Google Cloud credentials');
		if (hints.clouds?.azure.credentials) add('azure', 'Azure credentials');
	}
	const models: LlmModel[] = [];
	let incomplete = false;
	const choices = [];
	const inputs = [];
	for (const [provider, options] of sources) {
		const choice = selected[provider];
		const active = choice !== undefined && options.includes(choice);
		const label = providerDisplayName(provider, 'short');
		const providerFields = fields[provider as keyof typeof fields] ?? [];
		const details = providerFields
			.map(([field]) => (values[field] ?? defaults[field])?.trim())
			.filter(Boolean)
			.join(' · ');
		choices.push(
			<button
				key={provider}
				type="button"
				className={active ? 'provider-tile selected' : 'provider-tile'}
				aria-pressed={active}
				onClick={() => setSelected({ ...selected, [provider]: active ? undefined : options[0] })}
			>
				<span>
					<ProviderIcon provider={provider} />
					{label}
					<Check size={14} aria-hidden />
				</span>
				<small>{active ? choice : options[0]}</small>
				{details && <small>{details}</small>}
			</button>
		);
		if (!active) continue;
		if (options.length > 1) {
			inputs.push(
				<Field key={provider} label={`${label} credentials`}>
					<Select
						value={choice}
						options={options.map(value => ({ value, label: value }))}
						onChange={value => setSelected({ ...selected, [provider]: value })}
					/>
				</Field>
			);
		}
		const params: LlmParams = {};
		if (Object.hasOwn(apiKeyProviders, choice)) params.apiKey = `$${choice}`;
		if (provider === 'azure') params.azureResourceType = 'openAI';
		for (const [field, title] of providerFields) {
			const value = values[field] ?? defaults[field] ?? '';
			const onChange = (next: string) => setValues(current => ({ ...current, [field]: next }));
			if (value.trim()) params[field] = value.trim();
			else if (field !== 'vertexRegion') incomplete = true;
			inputs.push(
				<Field key={field} label={title}>
					{field === 'awsRegion' || field === 'vertexRegion' ? (
						<CloudRegionCombobox
							cloud={field === 'awsRegion' ? 'aws' : 'google'}
							ariaLabel={title}
							value={value}
							onChange={onChange}
							placeholder={field === 'vertexRegion' ? 'global' : undefined}
						/>
					) : (
						<Input value={value} onChange={event => onChange(event.target.value)} />
					)}
				</Field>
			);
		}
		models.push({
			provider,
			name: `${provider}/*`,
			params,
			transformation: { model: `llmRequest.model.stripPrefix("${provider}/")` }
		});
	}
	const picker = choices.length ? (
		<section className="startup-models">
			<strong>Which detected providers do you want to use?</strong>
			<div className="provider-tiles startup-choices">{choices}</div>
			{inputs}
		</section>
	) : null;
	return { picker, models, incomplete };
}
