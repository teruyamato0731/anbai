#ifndef ANBAI_READ_ITEM_H
#define ANBAI_READ_ITEM_H

#include <stddef.h>
#include <stdint.h>

/* This DTO is ours, not a mirror of a ROS structure. */
typedef struct {
  int32_t type;
  const char *name;
  size_t count;
  int64_t integer;
  double real;
  const char *string;
} read_item;

#endif
