"""Start nodes using the actual ROS startup YAML override path."""
import sys

import rclpy
from rclpy.executors import SingleThreadedExecutor
from rclpy.node import Node

rclpy.init(args=["--ros-args", "--params-file", sys.argv[1]])
executor = SingleThreadedExecutor()
nodes = []
for name, namespace in (
    ("controller", "/wild"), ("controller", "/wild/deep"),
    ("late", "/wild"), ("controller", "/other_wild"), ("wild", "/"),
):
    node = Node(name, namespace=namespace, automatically_declare_parameters_from_overrides=True)
    executor.add_node(node)
    nodes.append(node)
print("WILDCARD_READY", flush=True)
try:
    executor.spin()
finally:
    for node in nodes:
        node.destroy_node()
    rclpy.shutdown()
