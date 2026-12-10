import { useQuery } from '@tanstack/react-query';
import { AutoComplete, Button, Input } from 'antd';
import type { DefaultOptionType } from 'antd/es/select';
import { ChevronDown, GitBranch } from 'lucide-react';
import { useMemo, useState } from 'react';

import { listCostModels } from '@/api/costsApi';
import { catalogProviderKeys } from '@/components/CatalogModelSelector';
import { ProviderIcon } from '@/components/ProviderIcon';
import {
	catalogProviderName,
	isWildcardModelName,
	resolvedProviderLabel,
	selectedConfiguredModelName,
	wildcardCatalogPrefix,
	wildcardMatchesModel,
	wildcardModelPrefix
} from '@/modelResolution';
import type { LlmModel, LlmProvider, ProviderName } from '@/types';

/**
 * One picker for a routing target's full model name, such as `openai/gpt-5.4-mini`. Options are
 * grouped by configured model; a wildcard model lists the catalog models it serves.
 */
export function ModelTargetCombobox(props: {
	ariaLabel: string;
	value: string;
	baseModels: LlmModel[];
	virtualModels: string[];
	providers: LlmProvider[];
	onChange: (value: string) => void;
}) {
	const [open, setOpen] = useState(false);
	// The full list shows until the user types.
	const [filtering, setFiltering] = useState(false);
	const catalog = useQuery({
		queryKey: ['cost-models'],
		queryFn: listCostModels,
		staleTime: 60_000,
		retry: false
	});

	const groups = useMemo(() => {
		const catalogProviders = catalog.data?.providers ?? [];
		const result: Array<{
			title: string;
			provider: ProviderName | null;
			names: string[];
		}> = props.baseModels.map(model => {
			const provider = resolvedProviderLabel(model.provider, props.providers) as ProviderName;
			if (!isWildcardModelName(model.name))
				return { title: model.name, provider, names: [model.name] };
			const prefix = wildcardCatalogPrefix(model);
			const keys = catalogProviderKeys(catalogProviderName(model.provider, props.providers));
			const names =
				prefix === undefined
					? []
					: [
							...new Set(
								catalogProviders
									.filter(provider => keys.includes(provider.provider.toLowerCase()))
									.flatMap(provider => provider.models)
							)
						]
							.map(id => `${prefix}${id}`)
							.filter(name => wildcardMatchesModel(model.name, name))
							.sort((a, b) => a.localeCompare(b));
			// Without catalog models, offer the prefix to type after.
			return {
				title: model.name,
				provider,
				names: names.length ? names : [wildcardModelPrefix(model.name)]
			};
		});
		if (props.virtualModels.length) {
			result.push({
				title: 'Virtual models',
				provider: null,
				names: props.virtualModels
			});
		}
		return result;
	}, [catalog.data, props.baseModels, props.providers, props.virtualModels]);

	const query = filtering ? props.value.trim().toLowerCase() : '';
	const options: DefaultOptionType[] = [];
	for (const group of groups) {
		const names = query
			? group.names.filter(name => name.toLowerCase().includes(query))
			: group.names;
		if (!names.length) continue;
		const icon = group.provider ? (
			<ProviderIcon provider={group.provider} />
		) : (
			<GitBranch size={14} />
		);
		// A group of one is shown as that option alone.
		if (group.names.length === 1) {
			options.push({
				value: names[0],
				label: (
					<span className="model-target-group">
						{icon}
						{names[0]}
					</span>
				)
			});
			continue;
		}
		options.push({
			label: (
				<span className="model-target-group">
					{icon}
					{group.title}
				</span>
			),
			options: names.map(name => ({ value: name, label: name }))
		});
	}

	const selectedName = selectedConfiguredModelName(props.value, props.baseModels);
	// The lookup falls back to the first model; only a real match gets its icon.
	const selected = props.baseModels.find(
		model =>
			model.name === selectedName &&
			(model.name === props.value || wildcardMatchesModel(model.name, props.value))
	);
	const icon = selected ? (
		<ProviderIcon
			provider={resolvedProviderLabel(selected.provider, props.providers) as ProviderName}
		/>
	) : props.virtualModels.includes(props.value) ? (
		<GitBranch size={14} />
	) : null;

	return (
		<AutoComplete
			className="freeform-combobox model-target-combobox"
			classNames={{ popup: { root: 'freeform-combobox-menu model-target-menu' } }}
			popupMatchSelectWidth
			listHeight={320}
			transitionName=""
			filterOption={false}
			value={props.value}
			options={options}
			open={open}
			onOpenChange={next => {
				setOpen(next);
				if (!next) setFiltering(false);
			}}
			onChange={value => {
				setFiltering(true);
				props.onChange(value);
			}}
			notFoundContent="No matches. Any model name the gateway serves is allowed."
		>
			<Input
				aria-label={props.ariaLabel}
				placeholder="openai/gpt-5.4-mini"
				autoComplete="off"
				spellCheck={false}
				prefix={icon ?? <span className="model-target-icon-placeholder" />}
				onFocus={() => setOpen(true)}
				suffix={
					<Button
						type="text"
						size="small"
						aria-label={`Show ${props.ariaLabel} options`}
						icon={<ChevronDown size={15} />}
						onMouseDown={event => {
							event.preventDefault();
							event.stopPropagation();
						}}
						onClick={event => {
							event.stopPropagation();
							setFiltering(false);
							setOpen(!open);
						}}
					/>
				}
			/>
		</AutoComplete>
	);
}
