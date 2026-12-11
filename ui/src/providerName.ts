import type { ProviderName } from '@/types';

export const providerNames: ProviderName[] = [
	'openai',
	'anthropic',
	'gemini',
	'vertex',
	'bedrock',
	'azure',
	'copilot',
	'databricks',
	'typesafe',
	'cohere',
	'ollama',
	'baseten',
	'cerebras',
	'deepinfra',
	'deepseek',
	'groq',
	'huggingface',
	'mistral',
	'openrouter',
	'togetherai',
	'xai',
	'fireworks',
	'meta',
	'perplexity',
	'nebius',
	'coreweave',
	'custom'
];

/** The provider option a config spelling selects; the schema accepts both `openai` and `openAI`. */
export function canonicalProviderName(name: string): string {
	return name === 'openAI' ? 'openai' : name;
}
