/**
 * Typed AWS Security Hub API client. Security Hub is REST/JSON, so each
 * operation is an HTTP verb on its own path.
 */

import { ENDPOINT, authHeader, amzDate, loggedFetch } from "$lib/aws";

const SERVICE = "securityhub";

export interface Hub {
  hubArn: string;
  subscribedAt: string;
}

export interface Finding {
  id: string;
  productArn: string;
  title: string;
  severity: string;
  productName: string;
  workflowStatus: string;
  recordState: string;
  complianceStatus?: string;
  resourceIds: string[];
  updatedAt: string;
}

class SecurityHubError extends Error {
  constructor(
    message: string,
    readonly code: string,
  ) {
    super(message);
  }
}

async function request<T>(
  action: string,
  method: "GET" | "POST" | "DELETE",
  path: string,
  body?: Record<string, unknown>,
): Promise<T> {
  const opts: RequestInit = {
    method,
    headers: {
      "Content-Type": "application/json",
      Authorization: authHeader(SERVICE),
      "X-Amz-Date": amzDate(),
    },
  };
  if (body !== undefined) opts.body = JSON.stringify(body);
  const res = await loggedFetch(SERVICE, action, method, `${ENDPOINT}${path}`, opts);
  const text = await res.text();
  if (!res.ok) {
    let msg = text;
    let code = "";
    try {
      const data = JSON.parse(text) as {
        __type?: string;
        message?: string;
        Message?: string;
      };
      msg = data.message ?? data.Message ?? text;
      code = data.__type ?? "";
    } catch {
      // not JSON
    }
    throw new SecurityHubError(
      `Security Hub ${action} failed (HTTP ${res.status}): ${msg}`,
      code,
    );
  }
  return (text ? JSON.parse(text) : {}) as T;
}

/** The hub, or `null` when Security Hub is not enabled. */
export async function describeHub(): Promise<Hub | null> {
  try {
    const data = await request<{ HubArn: string; SubscribedAt: string }>(
      "DescribeHub",
      "GET",
      "/accounts",
    );
    return { hubArn: data.HubArn, subscribedAt: data.SubscribedAt };
  } catch (e) {
    if (e instanceof SecurityHubError && e.code === "InvalidAccessException") {
      return null;
    }
    throw e;
  }
}

export async function enableSecurityHub(): Promise<void> {
  await request("EnableSecurityHub", "POST", "/accounts", {});
}

interface RawFinding {
  Id: string;
  ProductArn: string;
  Title: string;
  ProductName?: string;
  Severity?: { Label?: string };
  Workflow?: { Status?: string };
  RecordState?: string;
  Compliance?: { Status?: string };
  Resources?: { Id: string }[];
  UpdatedAt: string;
}

/** Up to `limit` findings, newest first, following `NextToken`. */
export async function getFindings(limit = 500): Promise<Finding[]> {
  const out: Finding[] = [];
  let token: string | undefined;
  do {
    const data = await request<{ Findings: RawFinding[]; NextToken?: string }>(
      "GetFindings",
      "POST",
      "/findings",
      {
        MaxResults: 100,
        SortCriteria: [{ Field: "UpdatedAt", SortOrder: "desc" }],
        ...(token ? { NextToken: token } : {}),
      },
    );
    for (const f of data.Findings ?? []) {
      out.push({
        id: f.Id,
        productArn: f.ProductArn,
        title: f.Title,
        severity: f.Severity?.Label ?? "",
        productName: f.ProductName ?? "",
        workflowStatus: f.Workflow?.Status ?? "",
        recordState: f.RecordState ?? "",
        complianceStatus: f.Compliance?.Status,
        resourceIds: (f.Resources ?? []).map((r) => r.Id),
        updatedAt: f.UpdatedAt,
      });
    }
    token = data.NextToken;
  } while (token && out.length < limit);
  return out.slice(0, limit);
}
