cmake_minimum_required(VERSION 3.16)
project(anbai_parser_bridge LANGUAGES C CXX)

find_package(rcl_yaml_param_parser REQUIRED)
find_package(rcutils REQUIRED)
find_package(rclcpp REQUIRED)

add_library(anbai_parser_bridge STATIC parser.c effective.cpp)
set_target_properties(anbai_parser_bridge PROPERTIES
  C_STANDARD 11
  C_STANDARD_REQUIRED ON
  CXX_STANDARD 17
  CXX_STANDARD_REQUIRED ON
  POSITION_INDEPENDENT_CODE ON)
target_compile_options(anbai_parser_bridge PRIVATE -Wall -Wextra -Werror)
target_link_libraries(anbai_parser_bridge PRIVATE
  rcl_yaml_param_parser::rcl_yaml_param_parser rcutils::rcutils rclcpp::rclcpp)
