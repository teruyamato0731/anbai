"""Disposable ROS fixture for the isolated CLI smoke test."""
import time

import rclpy
from rclpy.executors import SingleThreadedExecutor
from rclpy.node import Node
from rclpy.parameter import Parameter
from rcl_interfaces.msg import ParameterDescriptor, ParameterValue
from rcl_interfaces.srv import GetParameters, ListParameters

rclpy.init(args=[])
executor = SingleThreadedExecutor()
target = Node("controller", namespace="/test")
sibling = Node("controller", namespace="/other")
disabled = Node("disabled", namespace="/test", start_parameter_services=False)
target.declare_parameter("enabled", True)
target.declare_parameter("gain", 1.25)
target.declare_parameter("count", -3)
target.declare_parameter("label", "left\nwheel")
target.declare_parameter("bits", [True, False])
target.declare_parameter("speeds", [1.0, -2.0])
target.declare_parameter("commands", ["go", "stop"])
target.declare_parameter("bytes", [b"\x00", b"\xff"])
target.declare_parameter("empty", Parameter.Type.INTEGER_ARRAY)
assert target.set_parameters_atomically(
    [Parameter("empty", Parameter.Type.INTEGER_ARRAY, [])]
).successful
target.declare_parameter("unset", None, ParameterDescriptor(dynamic_typing=True))
sibling.declare_parameter("gain", 99.0)
slow = Node("slow", namespace="/test", start_parameter_services=False)


def list_slow(request, response):
    response.result.names = ["delayed"]
    return response


def get_slow(request, response):
    assert request.names == ["delayed"]
    print("SLOW_GET_ENTERED", flush=True)
    time.sleep(6)
    response.values = [ParameterValue(type=2, integer_value=17)]
    return response


slow.create_service(ListParameters, "~/list_parameters", list_slow)
slow.create_service(GetParameters, "~/get_parameters", get_slow)
for node in (target, sibling, disabled, slow):
    executor.add_node(node)
print("FIXTURE_READY", flush=True)
executor.spin()
