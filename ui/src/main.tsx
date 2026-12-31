import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import {
	createHashHistory,
	createRootRoute,
	createRoute,
	createRouter,
	RouterProvider,
	redirect
} from '@tanstack/react-router';
import React from 'react';
import { createRoot } from 'react-dom/client';

import { routerBasePath } from '@/basePath';
import { registerPreload } from '@/components/lazyEditor';
import { Shell } from '@/components/Shell';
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
import { AboutSettingsPage } from '@/pages/settings/About';
import { AuthenticationSettingsPage } from '@/pages/settings/AuthenticationSettings';
import { ClientSetupSettingsPage } from '@/pages/settings/ClientSetupSettings';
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

const loadRawConfigPage = () => import('@/pages/RawConfig');
// Loading the page module registers its editor, so preloading it preloads the editor too.
registerPreload(loadRawConfigPage);
const LazyRawConfigPage = React.lazy(() =>
	loadRawConfigPage().then(module => ({
		default: module.RawConfigPage
	}))
);

const rootRoute = createRootRoute();

// Keep login outside Shell so it does not fetch protected application data.
const loginRoute = createRoute({
	getParentRoute: () => rootRoute,
	path: '/login',
	component: LoginPage
});

const appRoute = createRoute({
	getParentRoute: () => rootRoute,
	id: 'app',
	component: Shell
});

const indexRoute = createRoute({
	getParentRoute: () => appRoute,
	path: '/',
	component: HomePage
});

const dumpPoliciesRoute = createRoute({
	getParentRoute: () => appRoute,
	path: '/traffic/policies',
	component: DumpPoliciesPage
});

const modelsRoute = createRoute({
	getParentRoute: () => appRoute,
	path: '/llm/models',
	component: ModelsPage
});

const llmGetStartedRoute = createRoute({
	getParentRoute: () => appRoute,
	path: '/llm/get-started',
	component: LlmGetStartedPage
});

const providersRoute = createRoute({
	getParentRoute: () => appRoute,
	path: '/llm/providers',
	beforeLoad: ({ location }) => {
		const provider = new URLSearchParams(location.searchStr).get('provider');
		throw redirect({
			to: '/llm/models',
			replace: true,
			hash:
				provider === 'new'
					? 'add=provider'
					: provider
						? `provider=${encodeURIComponent(provider)}`
						: ''
		});
	}
});

const logsRoute = createRoute({
	getParentRoute: () => appRoute,
	path: '/llm/logs',
	component: LogsPage
});

const analyticsRoute = createRoute({
	getParentRoute: () => appRoute,
	path: '/llm/analytics',
	component: AnalyticsPage
});

const policiesRoute = createRoute({
	getParentRoute: () => appRoute,
	path: '/llm/policies',
	component: PoliciesPage
});

const guardrailsRoute = createRoute({
	getParentRoute: () => appRoute,
	path: '/llm/guardrails',
	component: GuardrailsPage
});

const costsRoute = createRoute({
	getParentRoute: () => appRoute,
	path: '/llm/costs',
	component: CostsPage
});

const legacyKeysRoute = createRoute({
	getParentRoute: () => appRoute,
	path: '/llm/keys',
	beforeLoad: () => {
		throw redirect({ to: '/access/api-keys', replace: true });
	}
});
const keysRoute = createRoute({
	getParentRoute: () => appRoute,
	path: '/access/api-keys',
	component: KeysPage
});

const playgroundRoute = createRoute({
	getParentRoute: () => appRoute,
	path: '/llm/playground',
	component: PlaygroundPage
});

const clientSetupRoute = createRoute({
	getParentRoute: () => appRoute,
	path: '/access/client-setup',
	component: ClientSetupPage
});
const legacyClientSetupRoutes = ['/llm/client-setup', '/mcp/client-setup'].map(path =>
	createRoute({
		getParentRoute: () => appRoute,
		path,
		beforeLoad: () => {
			throw redirect({ to: '/access/client-setup', replace: true });
		}
	})
);

const mcpServersRoute = createRoute({
	getParentRoute: () => appRoute,
	path: '/mcp/servers',
	component: McpServersPage
});

const mcpPoliciesRoute = createRoute({
	getParentRoute: () => appRoute,
	path: '/mcp/policies',
	component: McpPoliciesPage
});

const mcpGetStartedRoute = createRoute({
	getParentRoute: () => appRoute,
	path: '/mcp/get-started',
	component: McpGetStartedPage
});

const mcpPlaygroundRoute = createRoute({
	getParentRoute: () => appRoute,
	path: '/mcp/playground',
	component: McpPlaygroundPage
});

const trafficListenersRoute = createRoute({
	getParentRoute: () => appRoute,
	path: '/traffic/listeners',
	component: TrafficListenersPage
});

const trafficGatewaysRoute = createRoute({
	getParentRoute: () => appRoute,
	path: '/traffic/gateways',
	component: TrafficGatewaysPage
});

const trafficGetStartedRoute = createRoute({
	getParentRoute: () => appRoute,
	path: '/traffic/get-started',
	component: TrafficGetStartedPage
});

const trafficRoutesRoute = createRoute({
	getParentRoute: () => appRoute,
	path: '/traffic/routes',
	component: TrafficRoutesPage
});

const celRoute = createRoute({
	getParentRoute: () => appRoute,
	path: '/cel',
	component: CelPage
});

const rawConfigRoute = createRoute({
	getParentRoute: () => appRoute,
	path: '/raw-config',
	component: RawConfigRoute
});

const settingsRoute = createRoute({
	getParentRoute: () => appRoute,
	path: '/settings',
	component: SettingsLayout
});

const settingsIndexRoute = createRoute({
	getParentRoute: () => settingsRoute,
	path: '/',
	beforeLoad: () => {
		throw redirect({ to: settingsTabs[0].to, replace: true });
	}
});

const authenticationSettingsRoute = createRoute({
	getParentRoute: () => appRoute,
	path: '/access/authentication',
	component: AuthenticationSettingsPage
});

const uiSettingsRoute = createRoute({
	getParentRoute: () => settingsRoute,
	path: '/ui',
	component: UiSettingsPage
});

const clientSetupSettingsRoute = createRoute({
	getParentRoute: () => settingsRoute,
	path: '/client-setup',
	component: ClientSetupSettingsPage
});

const observabilitySettingsRoute = createRoute({
	getParentRoute: () => settingsRoute,
	path: '/observability',
	component: ObservabilitySettingsPage
});

const aboutSettingsRoute = createRoute({
	getParentRoute: () => settingsRoute,
	path: '/about',
	component: AboutSettingsPage
});

function RawConfigRoute() {
	return (
		<React.Suspense
			fallback={
				<div className="page-stack">
					<p className="muted-copy">Loading raw configuration...</p>
				</div>
			}
		>
			<LazyRawConfigPage />
		</React.Suspense>
	);
}

const router = createRouter({
	...(import.meta.env.MODE === 'demo'
		? { history: createHashHistory() }
		: { basepath: routerBasePath() }),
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
			legacyKeysRoute,
			keysRoute,
			playgroundRoute,
			clientSetupRoute,
			mcpGetStartedRoute,
			mcpServersRoute,
			mcpPoliciesRoute,
			...legacyClientSetupRoutes,
			mcpPlaygroundRoute,
			trafficGetStartedRoute,
			trafficGatewaysRoute,
			trafficListenersRoute,
			trafficRoutesRoute,
			celRoute,
			authenticationSettingsRoute,
			settingsRoute.addChildren([
				settingsIndexRoute,
				uiSettingsRoute,
				clientSetupSettingsRoute,
				observabilitySettingsRoute,
				aboutSettingsRoute
			]),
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

const ReviewGuide =
	import.meta.env.MODE === 'demo' && import.meta.env.PR_REVIEW_GUIDE
		? React.lazy(() =>
				import('@/demo/ReviewGuide').then(module => ({ default: module.ReviewGuide }))
			)
		: null;

const rootElement = document.getElementById('root');
if (!rootElement) throw new Error('Missing root element');
createRoot(rootElement).render(
	<React.StrictMode>
		<QueryClientProvider client={queryClient}>
			<ThemeProvider>
				<RouterProvider router={router} />
				{ReviewGuide && (
					<React.Suspense fallback={null}>
						<ReviewGuide router={router} guide={import.meta.env.PR_REVIEW_GUIDE} />
					</React.Suspense>
				)}
			</ThemeProvider>
		</QueryClientProvider>
	</React.StrictMode>
);
