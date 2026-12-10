import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import {
	createRootRoute,
	createRoute,
	createRouter,
	RouterProvider,
	redirect
} from '@tanstack/react-router';
import React from 'react';
import { createRoot } from 'react-dom/client';

import { routerBasePath } from '@/basePath';
import { Shell } from '@/components/Shell';
import { initI18n, tr, useAppLanguage } from '@/i18n';
import { CelPage } from '@/pages/Cel';
import { ClientSetupPage } from '@/pages/ClientSetup';
import { CostsPage } from '@/pages/Costs';
import { DumpPoliciesPage } from '@/pages/DumpPolicies';
import { LlmGetStartedPage, McpGetStartedPage, TrafficGetStartedPage } from '@/pages/GetStarted';
import { GuardrailsPage } from '@/pages/Guardrails';
import { HomePage } from '@/pages/Home';
import { KeysPage } from '@/pages/Keys';
import { LoginPage } from '@/pages/Login';
import { AnalyticsPage, LogsPage } from '@/pages/Logs';
import { McpPlaygroundPage } from '@/pages/McpPlayground';
import { McpServersPage } from '@/pages/McpServers';
import { ModelsPage } from '@/pages/Models';
import { PlaygroundPage } from '@/pages/Playground';
import { McpPoliciesPage, PoliciesPage } from '@/pages/Policies';
import { ProvidersPage } from '@/pages/Providers';
import { ObservabilitySettingsPage } from '@/pages/settings/ObservabilitySettings';
import { SettingsLayout, settingsTabs } from '@/pages/settings/Settings';
import { UiSettingsPage } from '@/pages/settings/UiSettings';
import { TrafficGatewaysPage } from '@/pages/TrafficGateways';
import { TrafficListenersPage } from '@/pages/TrafficListeners';
import { TrafficRoutesPage } from '@/pages/TrafficRoutes';
import { ThemeProvider } from '@/theme';
import '@fontsource/geist-sans/latin-400.css';
import '@fontsource/geist-sans/latin-500.css';
import '@fontsource/geist-sans/latin-600.css';
import '@fontsource/geist-sans/latin-700.css';
import '@/styles.css';
import '@/styles/analytics.css';

const LazyRawConfigPage = React.lazy(() =>
	import('@/pages/RawConfig').then(module => ({
		default: module.RawConfigPage
	}))
);

function localizedRoute(Component: React.ComponentType) {
	return function LocalizedRoute() {
		useAppLanguage();
		return <Component />;
	};
}

const rootRoute = createRootRoute();

// Keep login outside Shell so it does not fetch protected application data.
const loginRoute = createRoute({
	getParentRoute: () => rootRoute,
	path: '/login',
	component: localizedRoute(LoginPage)
});

const appRoute = createRoute({
	getParentRoute: () => rootRoute,
	id: 'app',
	component: localizedRoute(Shell)
});

const indexRoute = createRoute({
	getParentRoute: () => appRoute,
	path: '/',
	component: localizedRoute(HomePage)
});

const dumpPoliciesRoute = createRoute({
	getParentRoute: () => appRoute,
	path: '/traffic/policies',
	component: localizedRoute(DumpPoliciesPage)
});

const modelsRoute = createRoute({
	getParentRoute: () => appRoute,
	path: '/llm/models',
	component: localizedRoute(ModelsPage)
});

const llmGetStartedRoute = createRoute({
	getParentRoute: () => appRoute,
	path: '/llm/get-started',
	component: localizedRoute(LlmGetStartedPage)
});

const providersRoute = createRoute({
	getParentRoute: () => appRoute,
	path: '/llm/providers',
	component: localizedRoute(ProvidersPage)
});

const logsRoute = createRoute({
	getParentRoute: () => appRoute,
	path: '/llm/logs',
	component: localizedRoute(LogsPage)
});

const analyticsRoute = createRoute({
	getParentRoute: () => appRoute,
	path: '/llm/analytics',
	component: localizedRoute(AnalyticsPage)
});

const policiesRoute = createRoute({
	getParentRoute: () => appRoute,
	path: '/llm/policies',
	component: localizedRoute(PoliciesPage)
});

const guardrailsRoute = createRoute({
	getParentRoute: () => appRoute,
	path: '/llm/guardrails',
	component: localizedRoute(GuardrailsPage)
});

const costsRoute = createRoute({
	getParentRoute: () => appRoute,
	path: '/llm/costs',
	component: localizedRoute(CostsPage)
});

const keysRoute = createRoute({
	getParentRoute: () => appRoute,
	path: '/llm/keys',
	component: localizedRoute(KeysPage)
});

const playgroundRoute = createRoute({
	getParentRoute: () => appRoute,
	path: '/llm/playground',
	component: localizedRoute(PlaygroundPage)
});

const clientSetupRoute = createRoute({
	getParentRoute: () => appRoute,
	path: '/llm/client-setup',
	component: localizedRoute(ClientSetupPage)
});

const mcpServersRoute = createRoute({
	getParentRoute: () => appRoute,
	path: '/mcp/servers',
	component: localizedRoute(McpServersPage)
});

const mcpPoliciesRoute = createRoute({
	getParentRoute: () => appRoute,
	path: '/mcp/policies',
	component: localizedRoute(McpPoliciesPage)
});

const mcpGetStartedRoute = createRoute({
	getParentRoute: () => appRoute,
	path: '/mcp/get-started',
	component: localizedRoute(McpGetStartedPage)
});

const mcpPlaygroundRoute = createRoute({
	getParentRoute: () => appRoute,
	path: '/mcp/playground',
	component: localizedRoute(McpPlaygroundPage)
});

const trafficListenersRoute = createRoute({
	getParentRoute: () => appRoute,
	path: '/traffic/listeners',
	component: localizedRoute(TrafficListenersPage)
});

const trafficGatewaysRoute = createRoute({
	getParentRoute: () => appRoute,
	path: '/traffic/gateways',
	component: localizedRoute(TrafficGatewaysPage)
});

const trafficGetStartedRoute = createRoute({
	getParentRoute: () => appRoute,
	path: '/traffic/get-started',
	component: localizedRoute(TrafficGetStartedPage)
});

const trafficRoutesRoute = createRoute({
	getParentRoute: () => appRoute,
	path: '/traffic/routes',
	component: localizedRoute(TrafficRoutesPage)
});

const celRoute = createRoute({
	getParentRoute: () => appRoute,
	path: '/cel',
	component: localizedRoute(CelPage)
});

const rawConfigRoute = createRoute({
	getParentRoute: () => appRoute,
	path: '/raw-config',
	component: localizedRoute(RawConfigRoute)
});

const settingsRoute = createRoute({
	getParentRoute: () => appRoute,
	path: '/settings',
	component: localizedRoute(SettingsLayout)
});

const settingsIndexRoute = createRoute({
	getParentRoute: () => settingsRoute,
	path: '/',
	beforeLoad: () => {
		throw redirect({ to: settingsTabs[0].to, replace: true });
	}
});

const uiSettingsRoute = createRoute({
	getParentRoute: () => settingsRoute,
	path: '/ui',
	component: localizedRoute(UiSettingsPage)
});

const observabilitySettingsRoute = createRoute({
	getParentRoute: () => settingsRoute,
	path: '/observability',
	component: localizedRoute(ObservabilitySettingsPage)
});

function RawConfigRoute() {
	return (
		<React.Suspense
			fallback={
				<div className="page-stack">
					<p className="muted-copy">{tr('shell.loadingRawConfiguration')}</p>
				</div>
			}
		>
			<LazyRawConfigPage />
		</React.Suspense>
	);
}

const router = createRouter({
	basepath: routerBasePath(),
	routeTree: rootRoute.addChildren([
		loginRoute,
		appRoute.addChildren([
			indexRoute,
			dumpPoliciesRoute,
			llmGetStartedRoute,
			modelsRoute,
			providersRoute,
			policiesRoute,
			guardrailsRoute,
			costsRoute,
			logsRoute,
			analyticsRoute,
			keysRoute,
			playgroundRoute,
			clientSetupRoute,
			mcpGetStartedRoute,
			mcpServersRoute,
			mcpPoliciesRoute,
			mcpPlaygroundRoute,
			trafficGetStartedRoute,
			trafficGatewaysRoute,
			trafficListenersRoute,
			trafficRoutesRoute,
			celRoute,
			settingsRoute.addChildren([settingsIndexRoute, uiSettingsRoute, observabilitySettingsRoute]),
			rawConfigRoute
		])
	])
});

declare module '@tanstack/react-router' {
	interface Register {
		router: typeof router;
	}
}

const queryClient = new QueryClient({
	defaultOptions: {
		queries: {
			staleTime: 5_000,
			refetchOnWindowFocus: false
		}
	}
});

const rootElement = document.getElementById('root');
if (!rootElement) throw new Error('Missing root element');
void initI18n().then(() => {
	createRoot(rootElement).render(
		<React.StrictMode>
			<QueryClientProvider client={queryClient}>
				<ThemeProvider>
					<RouterProvider router={router} />
				</ThemeProvider>
			</QueryClientProvider>
		</React.StrictMode>
	);
});
