#include <algorithm>
#include <cstddef>
#include <cstdint>
#include <cstring>
#include <map>
#include <memory>
#include <set>
#include <string>
#include <utility>
#include <vector>

#include <rcl_yaml_param_parser/parser.h>
#include <rclcpp/parameter_map.hpp>
#include <rcutils/allocator.h>

// No C++ objects or exceptions cross this private ABI.
#include "read_item.h"

struct effective_handle {
  std::vector<rclcpp::Parameter> values;
  // Populated atomically only after the ordered native sequence agrees with
  // the whole-file API. Rust separately verifies the source AST.
  std::vector<std::string> selectors;
  std::vector<std::string> matched_selectors;
  std::map<std::string, std::string> origins;
};

namespace {
using Parameters = std::vector<rclcpp::Parameter>;

std::uint64_t double_bits(double value) {
  std::uint64_t bits;
  static_assert(sizeof(value) == sizeof(bits), "unexpected double size");
  std::memcpy(&bits, &value, sizeof(bits));
  return bits;
}

bool same_parameter(const rclcpp::Parameter& a, const rclcpp::Parameter& b) {
  if (a.get_name() != b.get_name() || a.get_type() != b.get_type()) return false;
  using rclcpp::ParameterType;
  if (a.get_type() == ParameterType::PARAMETER_DOUBLE) {
    return double_bits(a.as_double()) == double_bits(b.as_double());
  }
  if (a.get_type() == ParameterType::PARAMETER_DOUBLE_ARRAY) {
    const auto& av = a.as_double_array();
    const auto& bv = b.as_double_array();
    return av.size() == bv.size() &&
      std::equal(av.begin(), av.end(), bv.begin(),
        [](double x, double y) { return double_bits(x) == double_bits(y); });
  }
  return a == b;
}

// The path must be the private immutable YAML snapshot used by the value
// reader, not a concurrently editable original file.
void collect_origins(effective_handle& handle, const char* path, const char* fqn,
                     const Parameters& full) {
  auto owner = std::unique_ptr<rcl_params_t, decltype(&rcl_yaml_node_struct_fini)>(
    rcl_yaml_node_struct_init(rcutils_get_default_allocator()),
    &rcl_yaml_node_struct_fini);
  if (!owner || !rcl_parse_yaml_file(path, owner.get())) return;
  std::set<std::string> unique_selectors;
  std::vector<std::string> selectors;
  std::vector<std::string> matched_selectors;
  std::map<std::string, std::string> origins;
  Parameters concatenated;

  for (std::size_t n = 0; n < owner->num_nodes; ++n) {
    const char* raw = owner->node_names[n];
    if (!raw || !*raw) return;
    const std::string selector = raw[0] == '/' ? raw : std::string("/") + raw;
    if (!unique_selectors.insert(selector).second) return;
    selectors.push_back(selector);
    const auto& node = owner->params[n];
    std::set<std::string> names;
    for (std::size_t p = 0; p < node.num_params; ++p) {
      const char* name = node.parameter_names[p];
      if (!name || !names.insert(name).second) return;
    }

    // Borrow one original native node entry. Never mutate or finalize this
    // view; owner retains all parser memory until the end of this function.
    rcl_params_t view = *owner;
    view.num_nodes = 1;
    view.capacity_nodes = 1;
    view.node_names = owner->node_names + n;
    view.params = owner->params + n;
    const auto matched = rclcpp::parameter_map_from(&view, fqn);
    if (matched.empty()) continue;
    if (matched.size() != 1 || matched.count(fqn) != 1) return;
    matched_selectors.push_back(selector);
    for (const auto& parameter : matched.at(fqn)) {
      concatenated.push_back(parameter);
      origins.insert_or_assign(parameter.get_name(), selector);
    }
  }

  if (concatenated.size() != full.size() ||
      !std::equal(concatenated.begin(), concatenated.end(), full.begin(), same_parameter)) {
    return;
  }
  handle.selectors = std::move(selectors);
  handle.matched_selectors = std::move(matched_selectors);
  handle.origins = std::move(origins);
}
} // namespace

extern "C" effective_handle* anbai_effective_open(
    const char* path, const char* fqn, int with_origins, int allow_unmatched) noexcept {
  try {
    if (!path || !fqn || fqn[0] != '/') return nullptr;
    auto parameters = rclcpp::parameter_map_from_yaml_file(path, fqn);
    const auto selected = parameters.find(fqn);
    if (selected == parameters.end() && (!allow_unmatched || !parameters.empty())) return nullptr;
    const Parameters empty;
    const auto& full = selected == parameters.end() ? empty : selected->second;
    std::map<std::string, rclcpp::Parameter> effective;
    // rclcpp resolves selectors and returns matching parameters in declaration
    // order. Its startup resolver assigns successive values by name, so retain
    // the last value rather than defining a separate selector precedence.
    for (const auto& parameter : full) {
      effective.insert_or_assign(parameter.get_name(), parameter);
    }
    auto handle = std::make_unique<effective_handle>();
    for (const auto& entry : effective) {
      handle->values.push_back(entry.second);
    }
    if (with_origins) {
      // A failed provenance check must not invent origins or prevent a
      // usable read-only effective-value comparison.
      try {
        collect_origins(*handle, path, fqn, full);
      } catch (...) {
        handle->selectors.clear();
        handle->origins.clear();
      }
    }
    return handle.release();
  } catch (...) {
    return nullptr;
  }
}

extern "C" void anbai_effective_close(effective_handle* handle) noexcept {
  delete handle;
}

extern "C" std::size_t anbai_effective_count(const effective_handle* handle) noexcept {
  return handle ? handle->values.size() : 0;
}

// Borrowed pointers remain valid while the owned effective handle lives.
extern "C" std::size_t anbai_effective_selector_count(const effective_handle* handle) noexcept {
  return handle ? handle->selectors.size() : 0;
}

extern "C" const char* anbai_effective_selector(
    const effective_handle* handle, std::size_t index) noexcept {
  return handle && index < handle->selectors.size() ? handle->selectors[index].c_str() : nullptr;
}

extern "C" std::size_t anbai_effective_matched_count(const effective_handle* handle) noexcept {
  return handle ? handle->matched_selectors.size() : 0;
}

extern "C" const char* anbai_effective_matched(
    const effective_handle* handle, std::size_t index) noexcept {
  return handle && index < handle->matched_selectors.size() ?
    handle->matched_selectors[index].c_str() : nullptr;
}

extern "C" const char* anbai_effective_origin(
    const effective_handle* handle, std::size_t index) noexcept {
  try {
    if (!handle || index >= handle->values.size()) return nullptr;
    const auto found = handle->origins.find(handle->values[index].get_name());
    return found == handle->origins.end() ? nullptr : found->second.c_str();
  } catch (...) {
    return nullptr;
  }
}

extern "C" int anbai_effective_item(
    const effective_handle* handle, std::size_t p, std::size_t e, read_item* out) noexcept {
  try {
    if (!handle || !out || p >= handle->values.size()) return 0;
    const auto& value = handle->values[p];
    *out = {};
    out->name = value.get_name().c_str();
    out->type = static_cast<std::int32_t>(value.get_type());
    out->count = 1;
    using rclcpp::ParameterType;
    switch (value.get_type()) {
      case ParameterType::PARAMETER_BOOL:
        out->integer = value.as_bool();
        break;
      case ParameterType::PARAMETER_INTEGER:
        out->integer = value.as_int();
        break;
      case ParameterType::PARAMETER_DOUBLE:
        out->real = value.as_double();
        break;
      case ParameterType::PARAMETER_STRING:
        out->string = value.as_string().c_str();
        break;
      case ParameterType::PARAMETER_BOOL_ARRAY:
        out->count = value.as_bool_array().size();
        if (e >= out->count) return 0;
        out->integer = value.as_bool_array()[e];
        break;
      case ParameterType::PARAMETER_INTEGER_ARRAY:
        out->count = value.as_integer_array().size();
        if (e >= out->count) return 0;
        out->integer = value.as_integer_array()[e];
        break;
      case ParameterType::PARAMETER_DOUBLE_ARRAY:
        out->count = value.as_double_array().size();
        if (e >= out->count) return 0;
        out->real = value.as_double_array()[e];
        break;
      case ParameterType::PARAMETER_STRING_ARRAY:
        out->count = value.as_string_array().size();
        if (e >= out->count) return 0;
        out->string = value.as_string_array()[e].c_str();
        break;
      default:
        // Preserve the production bridge's supported types, including rejection
        // of NOT_SET, byte arrays and empty arrays.
        return 0;
    }
    return e < out->count;
  } catch (...) {
    return 0;
  }
}
