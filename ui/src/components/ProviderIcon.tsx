import agwIcon from '@/assets/agw-icon.svg';
import anthropicIcon from '@/assets/providers/anthropic.svg';
import azureIcon from '@/assets/providers/azure.svg';
import basetenIcon from '@/assets/providers/baseten.svg';
import bedrockIcon from '@/assets/providers/bedrock.svg';
import cerebrasIcon from '@/assets/providers/cerebras.svg';
import cohereIcon from '@/assets/providers/cohere.svg';
import copilotIcon from '@/assets/providers/copilot.svg';
import coreweaveIcon from '@/assets/providers/coreweave.svg';
import coreweaveDarkIcon from '@/assets/providers/coreweave-dark.svg';
import databricksIcon from '@/assets/providers/databricks.svg';
import deepinfraIcon from '@/assets/providers/deepinfra.svg';
import deepseekIcon from '@/assets/providers/deepseek.svg';
import fireworksIcon from '@/assets/providers/fireworks.svg';
import geminiIcon from '@/assets/providers/gemini.svg';
import groqIcon from '@/assets/providers/groq.svg';
import huggingfaceIcon from '@/assets/providers/huggingface.svg';
import metaIcon from '@/assets/providers/meta.svg';
import mistralIcon from '@/assets/providers/mistral.svg';
import nebiusIcon from '@/assets/providers/nebius.svg';
import ollamaIcon from '@/assets/providers/ollama.svg';
import openAiIcon from '@/assets/providers/openai.svg';
import opencodeIcon from '@/assets/providers/opencode.svg';
import openrouterIcon from '@/assets/providers/openrouter.svg';
import perplexityIcon from '@/assets/providers/perplexity.svg';
import togetheraiIcon from '@/assets/providers/togetherai.svg';
import typesafeIcon from '@/assets/providers/typesafe.svg';
import typesafeDarkIcon from '@/assets/providers/typesafe-dark.svg';
import vertexIcon from '@/assets/providers/vertex.svg';
import workersaiIcon from '@/assets/providers/workersai.svg';
import xaiIcon from '@/assets/providers/xai.svg';
import { providerDisplayName } from '@/config';
import type { ProviderName } from '@/types';

const providerIcons: Record<string, string> = {
	openai: openAiIcon,
	openAI: openAiIcon,
	anthropic: anthropicIcon,
	gemini: geminiIcon,
	vertex: vertexIcon,
	bedrock: bedrockIcon,
	azure: azureIcon,
	copilot: copilotIcon,
	databricks: databricksIcon,
	typesafe: typesafeIcon,
	cohere: cohereIcon,
	ollama: ollamaIcon,
	baseten: basetenIcon,
	cerebras: cerebrasIcon,
	deepinfra: deepinfraIcon,
	deepseek: deepseekIcon,
	groq: groqIcon,
	huggingface: huggingfaceIcon,
	mistral: mistralIcon,
	openrouter: openrouterIcon,
	togetherai: togetheraiIcon,
	xai: xaiIcon,
	fireworks: fireworksIcon,
	meta: metaIcon,
	perplexity: perplexityIcon,
	nebius: nebiusIcon,
	coreweave: coreweaveIcon,
	workersai: workersaiIcon,
	opencode: opencodeIcon,
	custom: agwIcon
};

const darkProviderIcons: Record<string, string> = {
	typesafe: typesafeDarkIcon,
	coreweave: coreweaveDarkIcon
};

const monochromeProviders = new Set<string>([
	'openai',
	'openAI',
	'anthropic',
	'baseten',
	'copilot',
	'nebius',
	'ollama',
	'opencode',
	'openrouter',
	'togetherai',
	'xai'
]);

export function ProviderIcon(props: { provider: ProviderName | string }) {
	const icon = providerIcons[props.provider];
	if (!icon)
		return (
			<span className="provider-icon provider-icon-fallback">
				{providerInitials(props.provider)}
			</span>
		);
	const darkIcon = darkProviderIcons[props.provider];
	if (darkIcon)
		return (
			<>
				<img className="provider-icon provider-icon-light" src={icon} alt="" aria-hidden="true" />
				<img
					className="provider-icon provider-icon-dark"
					src={darkIcon}
					alt=""
					aria-hidden="true"
				/>
			</>
		);
	return (
		<img
			className={
				monochromeProviders.has(props.provider)
					? 'provider-icon provider-icon-mono'
					: 'provider-icon'
			}
			src={icon}
			alt=""
			aria-hidden="true"
		/>
	);
}

function providerInitials(provider: ProviderName | string) {
	const display = providerDisplayName(provider);
	const words = display.split(/\s+/).filter(Boolean);
	if (words.length === 1) return words[0].slice(0, 2).toUpperCase();
	return words
		.slice(0, 2)
		.map(word => word[0])
		.join('')
		.toUpperCase();
}

// A provider logo sized as the icon of a select option.
export function ProviderOptionIcon(props: { src: string; mono?: boolean }) {
	return (
		<img
			className={props.mono ? 'provider-option-icon provider-icon-mono' : 'provider-option-icon'}
			src={props.src}
			alt=""
			aria-hidden="true"
		/>
	);
}
