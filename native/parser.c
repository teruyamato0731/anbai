/* Private parser bridge. ROS layout stays on the C side, compiled with installed headers. */
#include <stdbool.h>
#include <stdint.h>
#include <stdlib.h>
#include <string.h>

#include "rcl_yaml_param_parser/parser.h"

typedef struct {
  rcl_params_t *owner;
  const rcl_node_params_t *node;
} read_handle;

/* This DTO is ours, not a mirror of a ROS structure. */
typedef struct {
  int32_t type;
  const char *name;
  size_t count;
  int64_t integer;
  double real;
  const char *string;
} read_item;

static read_handle *read_open(const char *path, const char *fqn, bool allow_patterns)
{
  rcl_params_t *parsed = rcl_yaml_node_struct_init(rcutils_get_default_allocator());
  if (!parsed) return NULL;
  if (!rcl_parse_yaml_file(path, parsed)) goto fail;
  const rcl_node_params_t *selected = NULL;
  for (size_t n = 0; n < parsed->num_nodes; ++n) {
    const char *name = parsed->node_names[n];
    if (!name || (!allow_patterns && strchr(name, '*'))) goto fail;
    const char *canonical = name[0] == '/' ? name + 1 : name;
    if (fqn[0] == '/' && strcmp(canonical, fqn + 1) == 0) {
      if (selected) goto fail;
      selected = &parsed->params[n];
    }
  }
  if (!selected) goto fail;
  read_handle *handle = malloc(sizeof(*handle));
  if (!handle) goto fail;
  *handle = (read_handle){parsed, selected};
  return handle;
fail:
  rcl_yaml_node_struct_fini(parsed);
  return NULL;
}

read_handle *anbai_read_open(const char *path, const char *fqn)
{
  return read_open(path, fqn, false);
}

/* Select the exact stored selector (not a wildcard expansion). Rust validates
 * and matches selector tokens only in the read-only comparison path. */
read_handle *anbai_read_open_selector(const char *path, const char *selector)
{
  return read_open(path, selector, true);
}

void anbai_read_close(read_handle *handle)
{
  rcl_yaml_node_struct_fini(handle->owner);
  free(handle);
}

size_t anbai_read_count(const read_handle *handle)
{
  return handle->node->num_params;
}

/* For scalars e=0; for arrays e is an element index.
 * Refuse unsupported types or empty arrays instead of guessing.
 * Any returned pointer is borrowed until close. */
int anbai_read_item(const read_handle *handle, size_t p, size_t e, read_item *out)
{
  if (p >= handle->node->num_params) return 0;
  const rcl_variant_t *v = &handle->node->parameter_values[p];
  *out = (read_item){.name = handle->node->parameter_names[p], .count = 1};
  if (!out->name) return 0;
  const int alternatives = !!v->bool_value + !!v->integer_value + !!v->double_value
    + !!v->string_value + !!v->byte_array_value + !!v->bool_array_value
    + !!v->integer_array_value + !!v->double_array_value + !!v->string_array_value;
  if (alternatives != 1) return 0;
  if (v->bool_value) {
    out->type = 1; out->integer = *v->bool_value;
  } else if (v->integer_value) {
    out->type = 2; out->integer = *v->integer_value;
  } else if (v->double_value) {
    out->type = 3; out->real = *v->double_value;
  } else if (v->string_value) {
    out->type = 4; out->string = v->string_value;
  } else if (v->bool_array_value) {
    out->type = 6; out->count = v->bool_array_value->size;
    if (e >= out->count || !v->bool_array_value->values) return 0;
    out->integer = v->bool_array_value->values[e];
  } else if (v->integer_array_value) {
    out->type = 7; out->count = v->integer_array_value->size;
    if (e >= out->count || !v->integer_array_value->values) return 0;
    out->integer = v->integer_array_value->values[e];
  } else if (v->double_array_value) {
    out->type = 8; out->count = v->double_array_value->size;
    if (e >= out->count || !v->double_array_value->values) return 0;
    out->real = v->double_array_value->values[e];
  } else if (v->string_array_value) {
    out->type = 9; out->count = v->string_array_value->size;
    if (e >= out->count || !v->string_array_value->data) return 0;
    out->string = v->string_array_value->data[e];
    if (!out->string) return 0;
  } else {
    return 0;
  }
  return e < out->count;
}

