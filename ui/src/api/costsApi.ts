import { requestJson } from '@/api/base';

export interface RefreshBaseCostsResponse {
	file?: string;
	providers: number;
	models: number;
}

export interface CostCatalogModelsResponse {
	loaded: boolean;
	providers: Array<{
		provider: string;
		models: string[];
	}>;
}

export interface CatalogRates {
	input?: string;
	output?: string;
	cacheRead?: string;
	cacheWrite?: string;
	cacheWriteDetails?: Record<string, string>;
	reasoning?: string;
	inputAudio?: string;
	outputAudio?: string;
	perPage?: string;
	perAudioMinute?: string;
}

export interface CatalogModel {
	name?: string;
	rates?: CatalogRates;
	tiers?: Array<{ serviceTier?: string; contextOver?: number; rates: CatalogRates }>;
	status?: string;
	released?: string;
	endpoints?: string[];
	tags?: string[];
	modalities?: { input?: string[]; output?: string[] };
	capabilities?: { toolCall?: boolean };
	reasoning?: { effort?: string[] };
}

export interface ModelCatalog {
	metadata?: { generatedAt: string };
	providers: Record<string, { models: Record<string, CatalogModel> }>;
}

export function getModelCatalog() {
	return requestJson<ModelCatalog | null>('/api/costs/catalog');
}

export function refreshBaseCosts() {
	return requestJson<RefreshBaseCostsResponse>('/api/costs/refresh-base', {
		method: 'POST'
	});
}

export function listCostModels() {
	return requestJson<CostCatalogModelsResponse>('/api/costs/models');
}
