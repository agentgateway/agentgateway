package authzen

import rego.v1

default allow := false

writes := {"POST", "PUT", "PATCH", "DELETE"}

needs := "tickets.write" if {
	input.action.name in writes
	contains(input.resource.id, "/tickets")
} else := "tickets.read"

allow if {
	needs in split(object.get(input.context, "scope", ""), " ")
}
