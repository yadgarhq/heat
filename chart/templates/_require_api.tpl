{{/*
THE RENDER CHECK: an apply-time `no matches for kind` turned into a render-time
refusal that names the prerequisite. Copied from task's chart (ADR-0679), with the
name and the message prefix changed: helm template names are global across the
parent's tree, so the name must be distinct per chart (ledger 1063).
*/}}
{{- define "heat.require-api" -}}
{{- $context := .context -}}
{{- if not ($context.Capabilities.APIVersions.Has .apiVersion) -}}
{{- fail (printf (join "" (list
      "heat: this render needs the API %s, which %s provides, and the target does not have it. "
      "%s is true, and that is what asked for it. Install %s in the target cluster, or set %s false. "
      "If you are rendering offline: helm does not populate .Capabilities.APIVersions with "
      "CRD-backed groups from anywhere but a live cluster, so pass --api-versions %s to render this."))
      .apiVersion .operator .toggle .operator .toggle .apiVersion) -}}
{{- end -}}
{{- end -}}
