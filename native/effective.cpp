#include <cstddef>
#include <cstdint>
#include <map>
#include <memory>
#include <string>
#include <vector>

#include <rclcpp/parameter_map.hpp>

// No C++ objects or exceptions cross this private ABI.
#include "read_item.h"

struct effective_handle {
  std::vector<rclcpp::Parameter> values;
};

extern "C" effective_handle* anbai_effective_open(const char* path, const char* fqn) noexcept {
  try {
    if (!path || !fqn || fqn[0] != '/') return nullptr;
    auto parameters = rclcpp::parameter_map_from_yaml_file(path, fqn);
    const auto selected = parameters.find(fqn);
    if (selected == parameters.end()) return nullptr;
    std::map<std::string, rclcpp::Parameter> effective;
    // rclcpp resolves selectors and returns matching parameters in declaration
    // order. Its startup resolver assigns successive values by name, so retain
    // the last value rather than defining a separate selector precedence.
    for (const auto& parameter : selected->second) {
      effective.insert_or_assign(parameter.get_name(), parameter);
    }
    auto handle = std::make_unique<effective_handle>();
    for (const auto& entry : effective) {
      handle->values.push_back(entry.second);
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
