import type en from '@/locales/en';
import type { LocaleShape } from '@/locales/types';
import { zhCNCore } from '@/locales/zh-CN/core';
import { zhCNLlmOps } from '@/locales/zh-CN/llmOps';
import { zhCNMcpTraffic } from '@/locales/zh-CN/mcpTraffic';
import { zhCNModels } from '@/locales/zh-CN/models';
import { zhCNPolicies } from '@/locales/zh-CN/policies';
import { zhCNTools } from '@/locales/zh-CN/tools';

const zhCN = {
	translation: {
		...zhCNCore,
		models: zhCNModels,
		llmOps: zhCNLlmOps,
		mcpTraffic: zhCNMcpTraffic,
		policies: zhCNPolicies,
		tools: zhCNTools
	}
} as const satisfies LocaleShape<typeof en>;

export default zhCN;
