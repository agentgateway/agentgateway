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
	'workersai',
	'opencode',
	'custom'
];

/** The provider option a config spelling selects; the schema accepts both `openai` and `openAI`. */
export function canonicalProviderName(name: string): string {
	return name === 'openAI' ? 'openai' : name;
}

export const apiKeyProviders: Record<string, Exclude<ProviderName, 'custom'>> = {
	ANTHROPIC_API_KEY: 'anthropic',
	AZURE_OPENAI_API_KEY: 'azure',
	COHERE_API_KEY: 'cohere',
	DATABRICKS_TOKEN: 'databricks',
	DEEPSEEK_API_KEY: 'deepseek',
	FIREWORKS_API_KEY: 'fireworks',
	GEMINI_API_KEY: 'gemini',
	GOOGLE_API_KEY: 'gemini',
	GROQ_API_KEY: 'groq',
	HF_TOKEN: 'huggingface',
	MISTRAL_API_KEY: 'mistral',
	OPENAI_API_KEY: 'openai',
	OPENCODE_API_KEY: 'opencode',
	OPENROUTER_API_KEY: 'openrouter',
	PERPLEXITY_API_KEY: 'perplexity',
	TOGETHER_API_KEY: 'togetherai',
	XAI_API_KEY: 'xai'
};

export function providerKeyOptions(provider: ProviderName, names: string[] = []) {
	const matches = names.filter(name => apiKeyProviders[name] === provider);
	return {
		preferred: matches[0],
		options: [...matches, ...names.filter(name => apiKeyProviders[name] !== provider)]
	};
}
