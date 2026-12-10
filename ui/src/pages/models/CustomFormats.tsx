import { Checkbox, Input } from 'antd';
import type { Dispatch, SetStateAction } from 'react';

import type { ProviderFormatConfig } from '@/gateway-config';
import { tr } from '@/i18n';
import type { SchemaHelp } from '@/schemaHelp';
import type { CustomProvider, LlmModel, ModelProvider, ProviderFormat } from '@/types';

const formats: ProviderFormat[] = [
	'completions',
	'messages',
	'responses',
	'embeddings',
	'anthropicTokenCount',
	'generateContent',
	'geminiCountTokens',
	'realtime',
	'rerank',
	'decisions',
	'systemOne',
	'transcription',
	'speech',
	'audioTranslation',
	'imageGeneration',
	'imageEdit',
	'imageVariation',
	'ocr'
];

function formatLabel(type: ProviderFormat): string {
	switch (type) {
		case 'completions':
			return tr('models.customFormats.formats.completions');
		case 'messages':
			return tr('models.customFormats.formats.messages');
		case 'responses':
			return tr('models.customFormats.formats.responses');
		case 'embeddings':
			return tr('models.customFormats.formats.embeddings');
		case 'anthropicTokenCount':
			return tr('models.customFormats.formats.anthropicTokenCount');
		case 'generateContent':
			return tr('models.customFormats.formats.generateContent');
		case 'geminiCountTokens':
			return tr('models.customFormats.formats.geminiCountTokens');
		case 'realtime':
			return tr('models.customFormats.formats.realtime');
		case 'rerank':
			return tr('models.customFormats.formats.rerank');
		case 'decisions':
			return tr('models.customFormats.formats.decisions');
		case 'systemOne':
			return tr('models.customFormats.formats.systemOne');
		case 'transcription':
			return tr('models.customFormats.formats.transcription');
		case 'speech':
			return tr('models.customFormats.formats.speech');
		case 'audioTranslation':
			return tr('models.customFormats.formats.audioTranslation');
		case 'imageGeneration':
			return tr('models.customFormats.formats.imageGeneration');
		case 'imageEdit':
			return tr('models.customFormats.formats.imageEdit');
		case 'imageVariation':
			return tr('models.customFormats.formats.imageVariation');
		case 'ocr':
			return tr('models.customFormats.formats.ocr');
	}
}

export function CustomFormats(props: {
	model: LlmModel;
	help: SchemaHelp;
	setModel: Dispatch<SetStateAction<LlmModel>>;
}) {
	const custom = customProvider(props.model.provider);

	function toggle(type: ProviderFormat, checked: boolean) {
		props.setModel(current => {
			const currentCustom = customProvider(current.provider);
			const nextFormats = checked
				? [...(currentCustom.formats ?? []), { type }]
				: (currentCustom.formats ?? []).filter(
						(format: ProviderFormatConfig) => format.type !== type
					);
			return {
				...current,
				provider: { custom: { ...currentCustom, formats: nextFormats } }
			};
		});
	}

	function setPath(type: ProviderFormat, path: string) {
		props.setModel(current => {
			if (typeof current.provider === 'string' || !('custom' in current.provider)) return current;
			return {
				...current,
				provider: {
					custom: {
						...current.provider.custom,
						formats: (current.provider.custom.formats ?? []).map((format: ProviderFormatConfig) =>
							format.type === type ? { ...format, path: path || null } : format
						)
					}
				}
			};
		});
	}

	return (
		<div className="format-grid">
			{formats.map(type => {
				const label = formatLabel(type);
				const selected = custom.formats?.find(
					(format: ProviderFormatConfig) => format.type === type
				);
				return (
					<div className="format-row" key={type}>
						<Checkbox
							className={selected ? 'format-toggle selected' : 'format-toggle'}
							checked={Boolean(selected)}
							onChange={event => toggle(type, event.target.checked)}
						>
							{label}
						</Checkbox>
						<Input
							aria-label={tr('models.customFormats.pathOverrideAria', { format: label })}
							disabled={!selected}
							value={selected?.path ?? ''}
							placeholder={props.help.field<ProviderFormatConfig>(
								'ProviderFormatConfig',
								'path',
								tr('models.customFormats.pathOverridePlaceholder')
							)}
							onChange={event => setPath(type, event.target.value)}
						/>
					</div>
				);
			})}
		</div>
	);
}

function customProvider(provider: ModelProvider): CustomProvider {
	if (typeof provider === 'object' && 'custom' in provider) return provider.custom;
	return { formats: [] };
}
