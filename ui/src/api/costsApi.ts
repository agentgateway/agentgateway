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

export interface CatalogModel {
	status?: string;
	released?: string;
	endpoints?: string[];
	tags?: string[];
	modalities?: { input?: string[]; output?: string[] };
	capabilities?: { toolCall?: boolean };
}

export interface ModelCatalog {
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
