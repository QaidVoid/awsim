<script lang="ts">
	import { onMount } from 'svelte';
	import { ServicePage, DataTable, EmptyState } from '$lib/components/service';
	import { Button } from '$lib/components/ui/button';
	import RefreshCwIcon from '@lucide/svelte/icons/refresh-cw';
	import ShieldAlertIcon from '@lucide/svelte/icons/shield-alert';
	import { toast } from 'svelte-sonner';
	import {
		describeHub,
		enableSecurityHub,
		getFindings,
		type Finding,
		type Hub
	} from '$lib/api/securityhub';

	let hub = $state<Hub | null>(null);
	let rows = $state<Finding[]>([]);
	let loading = $state(false);
	let loaded = $state(false);
	let enabling = $state(false);

	onMount(load);

	async function load() {
		loading = true;
		try {
			hub = await describeHub();
			rows = hub ? await getFindings() : [];
		} catch (e) {
			toast.error(e instanceof Error ? e.message : 'Failed to load findings');
		} finally {
			loading = false;
			loaded = true;
		}
	}

	async function enable() {
		enabling = true;
		try {
			await enableSecurityHub();
			toast.success('Security Hub enabled.');
			await load();
		} catch (e) {
			toast.error(e instanceof Error ? e.message : 'Failed to enable Security Hub');
		} finally {
			enabling = false;
		}
	}

	const severityClass: Record<string, string> = {
		CRITICAL: 'text-destructive font-semibold',
		HIGH: 'text-destructive',
		MEDIUM: 'text-amber-500',
		LOW: 'text-muted-foreground',
		INFORMATIONAL: 'text-muted-foreground'
	};
</script>

<ServicePage
	title="Security Hub"
	description="Findings in the AWS Security Finding Format, newest first."
>
	{#snippet actions()}
		<Button variant="ghost" size="xs" onclick={load} disabled={loading}>
			<RefreshCwIcon class={loading ? 'animate-spin' : ''} />
			Refresh
		</Button>
	{/snippet}

	{#if loaded && !hub}
		<EmptyState
			icon={ShieldAlertIcon}
			title="Security Hub is not enabled"
			description="Enable it in this account and Region to import and browse findings."
		>
			{#snippet action()}
				<Button size="sm" onclick={enable} disabled={enabling}>
					{enabling ? 'Enabling…' : 'Enable Security Hub'}
				</Button>
			{/snippet}
		</EmptyState>
	{:else}
		<div class="flex min-h-0 flex-1 flex-col gap-3 p-4">
			<h3 class="text-sm font-semibold">
				Findings
				<span class="ml-1 font-normal text-muted-foreground">({rows.length})</span>
			</h3>
			<DataTable
				{rows}
				{loading}
				columns={[
					{ key: 'severity', label: 'Severity', width: '120px', cell: severityCell },
					{ key: 'title', label: 'Title' },
					{ key: 'productName', label: 'Product', width: '140px' },
					{ key: 'workflowStatus', label: 'Workflow', width: '110px' },
					{ key: 'recordState', label: 'Record', width: '100px' },
					{ key: 'complianceStatus', label: 'Compliance', width: '130px' },
					{ key: 'resourceIds', label: 'Resource', mono: true, cell: resourceCell },
					{ key: 'updatedAt', label: 'Updated', width: '210px', mono: true }
				]}
				rowKey={(r) => `${r.productArn}/${r.id}`}
			>
				{#snippet empty()}
					<EmptyState
						icon={ShieldAlertIcon}
						title="No findings"
						description="Import findings with BatchImportFindings to see them here."
					/>
				{/snippet}
			</DataTable>
		</div>
	{/if}
</ServicePage>

{#snippet severityCell(row: Finding)}
	<span class={severityClass[row.severity] ?? ''}>{row.severity}</span>
{/snippet}

{#snippet resourceCell(row: Finding)}
	<span class="font-mono text-xs">{row.resourceIds.join(', ')}</span>
{/snippet}
