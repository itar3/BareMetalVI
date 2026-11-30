# `BAREMETAL_PIPELINE_COMPILE_QOS`

`BAREMETAL_PIPELINE_COMPILE_QOS`: the QoS class of the pipeline-compile threads (#605). Unset or `utility`: each thread puts itself in the utility class when it starts, so the scheduler gives the title's and the host's threads the performance cores first. `default`: the threads keep the class they were made with.
