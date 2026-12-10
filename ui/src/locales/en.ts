import { enCore } from '@/locales/en/core';
import { enLlmOps } from '@/locales/en/llmOps';
import { enMcpTraffic } from '@/locales/en/mcpTraffic';
import { enModels } from '@/locales/en/models';
import { enPolicies } from '@/locales/en/policies';
import { enTools } from '@/locales/en/tools';

const en = {
	translation: {
		...enCore,
		models: enModels,
		llmOps: enLlmOps,
		mcpTraffic: enMcpTraffic,
		policies: enPolicies,
		tools: enTools
	}
} as const;

export default en;
