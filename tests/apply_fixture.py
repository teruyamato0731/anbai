"""Disposable isolated fixture for actual ROS apply behavior."""
import time

import rclpy
from rclpy.executors import SingleThreadedExecutor
from rclpy.node import Node
from rcl_interfaces.msg import ParameterValue, SetParametersResult
from rcl_interfaces.srv import GetParameters, ListParameters, SetParametersAtomically

rclpy.init(args=[])
executor = SingleThreadedExecutor()
target = Node("target", namespace="/apply_test")
target.declare_parameter("gain", 1.0)
target.declare_parameter("label", "old")
target.declare_parameter("commands", ["old"])
target.declare_parameter("untouched", 42)
sibling = Node("sibling", namespace="/apply_test")
sibling.declare_parameter("gain", 1.0)
sibling.declare_parameter("label", "old")
observer = Node("observer", namespace="/outside")


def validate(parameters):
    print("TARGET_SET_ENTERED " + ",".join(p.name for p in parameters), flush=True)
    if any(p.name == "gain" and p.value > 10.0 for p in parameters):
        return SetParametersResult(successful=False, reason="gain too high")
    return SetParametersResult(successful=True)


target.add_on_set_parameters_callback(validate)


def custom_target(name, delay, apply, race=False):
    node = Node(name, namespace="/apply_test", start_parameter_services=False)
    state = {"value": 1, "gets": 0}

    def list_values(request, response):
        response.result.names = ["gain"]
        return response

    def get_values(request, response):
        assert request.names == ["gain"]
        state["gets"] += 1
        if race and state["gets"] == 2:
            state["value"] = 3
            print("PREFLIGHT_VALUE_CHANGED", flush=True)
        response.values = [ParameterValue(type=2, integer_value=state["value"])]
        return response

    def set_values(request, response):
        assert len(request.parameters) == 1
        assert request.parameters[0].name == "gain"
        assert request.parameters[0].value.type == 2
        print(f"{name.upper()}_SET_ENTERED", flush=True)
        if delay:
            time.sleep(delay)
        if apply:
            state["value"] = request.parameters[0].value.integer_value
        print(f"{name.upper()}_SET_FINISHED", flush=True)
        response.result.successful = True
        return response

    node.create_service(ListParameters, "~/list_parameters", list_values)
    node.create_service(GetParameters, "~/get_parameters", get_values)
    node.create_service(SetParametersAtomically, "~/set_parameters_atomically", set_values)
    return node


slow = custom_target("slow", 6.0, True)
mismatch = custom_target("mismatch", 0.0, False)
race = custom_target("race", 0.0, True, race=True)
for node in (target, sibling, slow, mismatch, race, observer):
    executor.add_node(node)
print("APPLY_FIXTURE_READY", flush=True)
executor.spin()
